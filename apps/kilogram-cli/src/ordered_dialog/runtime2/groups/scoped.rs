//! Room introductions are private to the selected, authenticated Direct link.
//! Ordinary room packets are admitted separately under authenticated leaf keys.
use super::*;
use crate::ordered_dialog::runtime2::scoped_rooms::{Candidate, Control, Incoming, InstalledInvitation, Offer, PendingControl};

const CONTROL_FRAME: &[u8] = b"scoped-room/v1/direct-control";
const DISCLOSURE_FRAME: &[u8] = b"scoped-direct/v1/disclosure-control";
mod carriers;

impl Owner2 {
    pub(super) fn scoped_removed_on(
        &mut self, record: &Record, context: u8, wire_id: Option<Id>, wall: u64,
    ) -> Result<Option<(Peer, Packet)>> {
        if db::scoped_context_index(context).is_none() {
            return Ok(None);
        }
        let Some(identity) = self.scoped_room_for(record)? else { return Ok(None); };
        if !identity.has_removal_routes() {
            return Ok(None);
        }
        let (snapshot, authority) = self.require(context, true)?;
        let reference = snapshot.context_ref.context("Removal carrier context")?;
        for target in identity.removal_targets(reference) {
            for debt in record.debts.iter().filter(|debt| debt.target == target && debt.membership
                && wall < debt.expires && wire_id.is_none_or(|wire| debt.wire_id == wire))
            {
                let packet = self.repository.group_packet(record.id(), debt.wire_id)?;
                if matches!(packet.data.payload, Payload::Removed { .. })
                    && identity.carry_removal(record, reference, authority.peers.each_ref(), wall, target).is_ok()
                {
                    return Ok(Some((target, packet)));
                }
            }
        }
        Ok(None)
    }

    pub(super) fn join_scoped_room(
        &mut self, root_dir: &std::path::Path,
        record: Record, invitation: Id, accept: bool,
    ) -> Result<()> {
        if record.phase == Phase::Joining && accept {
            let work = self.group_protect(record.id())?;
            ensure!(work.scoped_identity().and_then(|state| state.pending())
                .is_some_and(|pending| pending.offer.data.id == invitation), "Приглашение изменилось");
            return Ok(());
        }
        let mut incoming = self.scoped_incoming(&record)?.context("Приглашение больше недоступно")?;
        ensure!(incoming.offer.data.id == invitation && !incoming.declined, "Приглашение изменилось");
        let id = record.id();
        let creator = record.genesis.data.creator;
        let wall = now()?;
        let ordinal = self.repository.resolve_context(incoming.contact)?.ordinal();
        let (_, authority) = self.require(ordinal, false)?;
        let credentials = authority.peers.each_ref();
        let kind = Offer::verify(&incoming.offer, incoming.contact.context, credentials, wall)?;
        let mut change = Change::edit(record)?;
        if !accept {
            incoming.declined = true;
            change.apply.secrets = SecretChange::Replace(incoming.store()?);
            return self.save_group(change);
        }
        let profile = self.repository.account_profile()?;
        let cert = kilogram_identity::DeviceCertificate::decode_and_verify(&profile.enrollment.certificate)?;
        let root = kilogram_identity::AccountRootState::load(root_dir)?;
        ensure!(root.account_id().as_bytes() == &profile.account && cert.device_id() == self.device.device_id(),
            "Контекст приглашения изменился");
        let device = super::super::owner_scoped::LocalScopedDevice::issue(&root, &cert, wire::ScopedIdentityScope {
            purpose: match kind { Kind::Group => wire::ScopedPurpose::Group, Kind::Channel => wire::ScopedPurpose::Channel },
            id, incarnation: incoming.offer.data.entrant,
        })?;
        let keys = device.room_keys()?;
        let signer = keys.signer();
        let own = group::scoped::peer(device.grant())?;
        let mut work = WorkingMls::empty(id);
        let leaf = work.create_leaf_in(&signer, own, incoming.offer.data.entrant, invitation, kind.leaf(false))?;
        let proof = group::scoped::ScopedLeafProof::from_grant(kind, creator, leaf.clone(), device.grant())?;
        let publisher = incoming.offer.data.roster.iter().find(|proof| proof.leaf().data.peer == creator)
            .context("Приглашение не содержит автора комнаты")?;
        let route = group::scoped::CarrierIntent::capture(
            id, kind, creator, incoming.offer.data.head, [publisher, &proof], incoming.contact.context,
            credentials, shared_admin::random()?,
            incoming.offer.data.expires.checked_add(group::DELIVERY_TTL).context("Срок привязки")?,
        )?;
        let mut state = super::super::scoped_rooms::RoomIdentity::singleton(proof.clone(), keys)?;
        for member in incoming.offer.data.roster.iter() { state.add_proof(member.clone())?; }
        let candidate = Candidate {
            offer: Offer::reference(&incoming.offer)?, proof,
            package: group::Limited::new(work.key_package(&leaf)?)?,
            route: group::scoped::CarrierBinding::sign(&route, &signer)?,
        }.sign(&signer)?;
        Candidate::verify(&candidate, &incoming.offer, credentials, wall)?;
        state.set_pending(Some(PendingControl { contact: incoming.contact, offer: incoming.offer,
            candidate: Some(candidate.clone()), staged: Control::Candidate { room: id, candidate: Box::new(candidate) } }));
        work.set_scoped_identity(state)?;
        change.apply.record.phase = Phase::Joining;
        change.apply.record.local = Some(leaf);
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        self.save_group(change)
    }

    pub(in crate::ordered_dialog::runtime2) fn accept_scoped_room_candidate(
        &mut self, id: Id, head: Head, selection: Id,
    ) -> Result<()> {
        let record = self.group_record_exact(id, head)?;
        let kind = record.kind()?;
        let creator = record.genesis.data.creator;
        let mut work = self.group_protect(id)?;
        let state = work.scoped_identity_mut().context("Контекст комнаты изменился")?;
        ensure!(record.phase == Phase::Active && state.local().data.peer == creator, "Требуется решение создателя комнаты");
        let mut pending = state.pending().context("Приглашение больше недоступно")?.clone();
        let candidate = pending.candidate.as_ref().context("Ответ на приглашение ещё не получен")?;
        ensure!(matches!(pending.staged, Control::Offer(_)) && candidate.data.offer == selection && pending.offer.data.head == head,
            "Ответ на приглашение изменился");
        let ordinal = self.repository.resolve_context(pending.contact)?.ordinal();
        let (_, authority) = self.require(ordinal, false)?;
        let wall = now()?;
        let capture = Candidate::verify(candidate, &pending.offer, authority.peers.each_ref(), wall)?;
        let proof = &candidate.data.proof;
        let publisher = pending.offer.data.roster.iter().find(|proof| proof.leaf().data.peer == creator)
            .context("Приглашение не содержит автора комнаты")?;
        let binding = group::scoped::CarrierBinding::verify(
            [group::scoped::CarrierBinding::sign(&capture, &state.signer()?)?, candidate.data.route.clone()],
            &capture, [publisher, proof], creator, wall,
        )?;
        state.add_proof(proof.clone())?;
        state.install_carrier(pending.contact, proof.leaf().data.id, binding.clone())?;
        let mut change = Change::edit(record)?;
        let invitation = pending.offer.data.id;
        let expires = pending.offer.data.expires;
        let welcome = self.apply_invited_member(&mut change, &work, invitation, proof.leaf(), &candidate.data.package[..], Some(proof))?;
        ensure!(change.apply.record.kind()? == kind, "Контекст комнаты изменился");
        pending.staged = Control::Welcome { room: id, offer: selection, welcome: Box::new(welcome), binding };
        work.scoped_identity_mut().context("Контекст комнаты изменился")?.set_pending(Some(pending));
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        change.publication_gate = Some(PublicationGate {
            generation: self.repository.generation(), not_before: wall, expires,
        });
        self.save_group(change)
    }

    pub(super) fn invite_scoped_room(&mut self, record: Record, context: u8) -> Result<()> {
        ensure!(db::scoped_context_index(context).is_some() && context % 2 == 0,
            "Выберите подтверждённую контекстную переписку для приглашения");
        let id = record.id();
        let own = self.group_self_for(&record)?;
        ensure!(record.phase == Phase::Active && record.genesis.data.creator == own && record.roster.len() < group::MEMBERS,
            "Только создатель может пригласить участника в свободное место");
        let (direct, authority) = self.require(context, false)?;
        let reference = direct.context_ref.context("Контекстная переписка изменилась")?;
        let wall = now()?;
        let mut work = self.group_protect(id)?;
        let state = work.scoped_identity_mut().context("Сведения об идентичности комнаты недоступны")?;
        ensure!(state.pending().is_none_or(|pending| pending.offer.data.expires <= wall), "Сначала завершите текущее приглашение");
        ensure!(!state.carries(reference), "Собеседник уже связан с участником комнаты");
        let offer = Offer {
            id: shared_admin::random()?,
            genesis: record.genesis.clone(),
            head: record.head,
            entrant: shared_admin::random()?,
            direct: reference.context,
            credentials: authority.peers.each_ref().map(wire::RootVerifiedCredential::reference),
            roster: state.proofs(),
            expires: wall.checked_add(group::INVITATION_TTL).context("Срок приглашения")?,
        }.sign(&state.signer()?)?;
        Offer::verify(&offer, reference.context, authority.peers.each_ref(), wall)?;
        state.set_pending(Some(PendingControl { contact: reference, offer: offer.clone(), candidate: None,
            staged: Control::Offer(Box::new(offer)) }));
        let mut change = Change::edit(record)?;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        self.save_group(change)
    }

    pub(super) fn scoped_incoming(&self, record: &Record) -> Result<Option<Incoming>> {
        if record.phase != Phase::Invited || !Kind::genesis_mode(&record.genesis)?.1 { return Ok(None); }
        let raw = self.repository.group_secrets(record.id())?.context("Scoped invitation snapshot is missing")?;
        Incoming::load(&raw)
    }

    pub(super) fn scoped_pending_packet(&mut self, context: u8, peer: Peer, reference: Option<db::contacts::ContextRef>) -> Result<Option<Packet>> {
        if db::scoped_context_index(context).is_none() { return Ok(None); }
        let reference = reference.context("Scoped control contact")?;
        let wall = now()?;
        let mut records = self.repository.group_records()?;
        if records.is_empty() {
            return Ok(None);
        }
        let cursor = &mut self.scoped_room_cursor[context_index(context)];
        let turn = *cursor;
        *cursor = cursor.wrapping_add(1);
        let start = turn % records.len();
        let binding_first = turn / records.len() % 2 == 0;
        records.rotate_left(start);
        for record in records {
            let control = if let Some(incoming) = self.scoped_incoming(&record)? {
                if !incoming.declined || incoming.contact != reference || wall >= incoming.offer.data.expires { continue; }
                (incoming.offer.data.head, Control::Decline { room: record.id(), offer: Offer::reference(&incoming.offer)? })
            } else {
                let Some(state) = self.scoped_room_for(&record)? else { continue };
                let binding = state.pending_bind().filter(|pending| pending.contact == reference && wall < pending.expires)
                    .and_then(|pending| pending.outgoing().map(|control| (pending.offer.data.head, control)));
                let membership = state.pending().filter(|pending| pending.contact == reference && wall < pending.offer.data.expires)
                    .map(|pending| (pending.offer.data.head, pending.staged.clone()));
                let chosen = if binding_first { binding.or(membership) } else { membership.or(binding) };
                let Some(chosen) = chosen else { continue };
                chosen
            };
            #[cfg(test)]
            if self.diagnostics.enabled() {
                eprintln!("scope_room_egress kind={:?} type={}", record.kind()?, control.1.diagnostic_label());
            }
            return self.sign_scope_control(context, peer.device, record.id(), control.0, control.1).map(Some);
        }
        Ok(None)
    }

    pub(super) fn receive_scope_control(&mut self, link: &Link2, peer: Peer, packet: &Packet, raw: &[u8]) -> Result<Option<Packet>> {
        ensure!(db::scoped_context_index(link.c).is_some() && link.c % 2 == 0, "Scoped room control requires its private scoped contact");
        let (snapshot, authority) = self.file_link(link)?;
        let reference = snapshot.context_ref.context("Scoped control contact")?;
        let identity = self.context_device(link.c)?;
        ensure!(packet.data.target == *identity.device_id().as_bytes(), "Scoped room control target changed");
        packet.verify(peer.device, CONTROL_FRAME, group::MAX_CONTROL)?;
        let wall = now()?;
        let id = packet.data.group;
        let control: Control = group::decode(raw, group::MAX_CONTROL)?;
        #[cfg(test)]
        if self.diagnostics.enabled() {
            eprintln!("scope_room_ingress type={}", control.diagnostic_label());
        }
        match control {
            Control::Offer(offer) => {
                ensure!(offer.data.genesis.data.group == id && offer.data.head == packet.data.head,
                    "Scoped room control subject changed");
                Offer::verify(&offer, reference.context, authority.peers.each_ref(), wall)?;
                self.keep_scoped_room_invitation(reference, *offer)
            }
            Control::Candidate { room, candidate } => {
                ensure!(room == id, "Scoped candidate subject changed");
                let record = self.repository.group_record(id)?.context("Scoped room invitation changed")?;
                let mut work = self.group_protect(id)?;
                let state = work.scoped_identity_mut().context("Room state")?;
                let mut pending = state.pending().filter(|pending| pending.contact == reference)
                    .context("Scoped room invitation changed")?.clone();
                ensure!(packet.data.head == pending.offer.data.head, "Scoped candidate head changed");
                Candidate::verify(&candidate, &pending.offer, authority.peers.each_ref(), wall)?;
                if let Some(known) = &pending.candidate {
                    ensure!(known == candidate.as_ref(), "Conflicting approved room candidate");
                    return Ok(None);
                }
                ensure!(record.head == pending.offer.data.head && matches!(pending.staged, Control::Offer(_)), "Scoped candidate phase changed");
                pending.candidate = Some(*candidate);
                state.set_pending(Some(pending));
                let mut change = Change::edit(record)?;
                change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
                self.save_group(change)
            }
            Control::Decline { room, offer } => {
                ensure!(room == id, "Scoped decline subject changed");
                let record = self.group_record_exact(id, packet.data.head)?;
                let mut work = self.group_protect(id)?;
                let state = work.scoped_identity_mut().context("Room state")?;
                let pending = state.pending().filter(|pending| pending.contact == reference).context("Stale room decline")?;
                ensure!(matches!(pending.staged, Control::Offer(_)) && Offer::reference(&pending.offer)? == offer,
                    "Scoped decline invitation changed");
                state.set_pending(None);
                let mut change = Change::edit(record)?;
                change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
                self.save_group(change)
            }
            Control::Welcome { room, offer, welcome, binding } => {
                ensure!(room == id, "Scoped welcome subject changed");
                self.install_scoped_welcome(reference, authority.peers.each_ref(), packet.data.head, offer, *welcome, binding, wall)
            }
            Control::Installed { room, offer, head } => {
                ensure!(room == id, "Scoped receipt subject changed");
                let accepted = InstalledInvitation { offer, parent: packet.data.head, head };
                if !self.finalize_scoped_invitation(id, reference, accepted)? {
                    return Ok(None);
                }
                return self.sign_scope_control(link.c, peer.device, room, packet.data.head,
                    Control::Finalized { room, offer, head }).map(Some);
            }
            Control::Finalized { room, offer, head } => {
                ensure!(room == id, "Scoped final reply subject changed");
                let record = self.repository.group_record(id)?.context("Scoped final reply context changed")?;
                let mut work = self.group_protect(id)?;
                let state = work.scoped_identity_mut().context("Scoped final reply context changed")?;
                let Some(pending) = state.pending() else { return Ok(None); };
                ensure!(pending.contact == reference && pending.offer.data.head == packet.data.head
                    && Offer::reference(&pending.offer)? == offer
                    && matches!(pending.staged, Control::Installed { head: sent, .. } if sent == head),
                    "Scoped final reply binding changed");
                state.set_pending(None);
                let mut change = Change::edit(record)?;
                change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
                self.save_group(change)
            }
            control @ (Control::BindOffer { .. } | Control::BindAccepted { .. }
                | Control::BindInstalled { .. } | Control::BindFinalized { .. }) => {
                return self.receive_scoped_bind(id, packet.data.head, reference, authority.peers.each_ref(), control, wall)?
                    .map(|confirmation| self.sign_scope_control(link.c, peer.device, id, packet.data.head, confirmation)).transpose();
            }
        }?;
        Ok(None)
    }

    fn sign_scope_control(&self, c: u8, target: Id, room: Id, head: Head, control: Control) -> Result<Packet> {
        let payload = Payload::ScopedControl { control: group::Limited::new(group::encode(&control, group::MAX_CONTROL)?)? };
        Ok(Signed::new(self.context_device(c)?, CONTROL_FRAME, Message { group: room, head, target, payload }, group::MAX_CONTROL)?)
    }

    fn finalize_scoped_invitation(&mut self, id: Id, contact: db::contacts::ContextRef, value: InstalledInvitation) -> Result<bool> {
        let record = self.repository.group_record(id)?.context("Room receipt context changed")?;
        let mut work = self.group_protect(id)?;
        let state = work.scoped_identity_mut().context("Room receipt context changed")?;
        if state.finalizes(contact, value) {
            return Ok(true);
        }
        let Some(pending) = state.pending().filter(|pending| pending.contact == contact) else { return Ok(false); };
        if pending.offer.data.head != value.parent || Offer::reference(&pending.offer)? != value.offer
            || !matches!(&pending.staged, Control::Welcome { welcome, .. } if welcome.data.head == value.head)
        {
            return Ok(false);
        }
        state.finish_invitation(contact, value)?;
        state.set_pending(None);
        let mut change = Change::edit(record)?;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        self.save_group(change)?;
        Ok(true)
    }

    pub(super) fn scoped_disclosure_packet(&mut self, c: u8, peer: Peer) -> Result<Option<Packet>> {
        let Some(frame) = self.outgoing_disclosure(c)? else { return Ok(None); };
        let (snapshot, _) = self.require(c, true)?;
        let data = Message {
            group: snapshot.head.context,
            head: Head { epoch: 0, id: snapshot.head.epoch.context("Контекст ещё открывается")? },
            target: peer.device,
            payload: Payload::ScopedDisclosure { control: group::Limited::new(group::encode(&frame, wire::SCOPED_LINK_CAP)?)? },
        };
        Ok(Some(Signed::new(self.context_device(c)?, DISCLOSURE_FRAME, data, group::MAX_CONTROL)?))
    }

    pub(super) fn receive_scope_disclosure(&mut self, link: &Link2, peer: Peer, packet: &Packet, raw: &[u8]) -> Result<()> {
        ensure!(db::scoped_context_index(link.c).is_some() && link.c % 2 == 0, "Scoped Direct disclosure carrier");
        let (snapshot, _) = self.file_link(link)?;
        packet.verify(peer.device, DISCLOSURE_FRAME, group::MAX_CONTROL)?;
        ensure!(packet.data.group == snapshot.head.context
            && packet.data.head == (Head { epoch: 0, id: snapshot.head.epoch.context("Disclosure epoch")? })
            && packet.data.target == *self.context_device(link.c)?.device_id().as_bytes(),
            "Scoped disclosure transport binding changed");
        let frame = group::decode(raw, wire::SCOPED_LINK_CAP)?;
        self.ingest_disclosure(link.c, frame)
    }

    fn install_scoped_welcome(
        &mut self, reference: db::contacts::ContextRef, credentials: [&wire::RootVerifiedCredential; 2],
        parent: Head, offer: Id, packet: Packet, binding: group::scoped::CarrierBinding, wall: u64,
    ) -> Result<()> {
        let id = packet.data.group;
        let record = self.repository.group_record(id)?.context("Scoped welcome context changed")?;
        let kind = record.kind()?;
        let creator = record.genesis.data.creator;
        packet.verify(creator.device, kind.frame(), group::MAX_CONTROL)?;
        let Payload::Welcome { transition, welcome } = packet.data.payload else { anyhow::bail!("Expected scoped Welcome"); };
        self.check_transition(kind, true, id, creator, &transition)?;
        let next = &transition.data;
        let leaf = record.local.as_ref().context("Scoped welcome has no local KeyPackage")?.clone();
        ensure!(packet.data.head == next.head && packet.data.target == leaf.data.peer.device && next.parent == parent,
            "Scoped welcome target or head changed");
        let mut work = self.group_protect(id)?;
        let state = work.scoped_identity_mut().context("Scoped welcome context changed")?;
        let mut pending = state.pending().context("Scoped welcome was never accepted")?.clone();
        ensure!(pending.contact == reference && pending.offer.data.head == parent && Offer::reference(&pending.offer)? == offer,
            "Scoped welcome invitation changed");
        let candidate = pending.candidate.as_ref().context("Scoped welcome KeyPackage is absent")?;
        let captured = Candidate::verify(candidate, &pending.offer, credentials, wall)?;
        let publisher = pending.offer.data.roster.iter().find(|proof| proof.leaf().data.peer == creator)
            .context("Scoped welcome creator is absent")?;
        ensure!(binding.intent() == &captured, "Scoped welcome carrier changed");
        binding.check([publisher, &candidate.data.proof], creator, wall)?;
        if matches!(pending.staged, Control::Installed { head, .. } if head == next.head) {
            ensure!(self.group_child(&record, parent)?.is_some_and(|known| known == group::Decision::Commit(transition.clone())),
                "Scoped welcome conflicts with installed decision");
            return Ok(());
        }
        ensure!(record.phase == Phase::Joining && record.head == parent && leaf == *candidate.data.proof.leaf()
            && next.previous_roster == record.roster
            && matches!(&next.change, group::Change::ScopedAdd { invitation, member, proof }
                if *invitation == pending.offer.data.id && *member == leaf.data.id && proof.as_ref() == &candidate.data.proof),
            "Scoped welcome does not match the confirmed addition");
        let mut expected = record.roster.clone();
        expected.push(leaf.clone())?;
        ensure!(next.roster == expected, "Scoped welcome audience changed");
        state.install_carrier(reference, publisher.leaf().data.id, binding)?;
        pending.staged = Control::Installed { room: id, offer, head: next.head };
        state.set_pending(Some(pending));
        work.welcome(&welcome, creator, &leaf, next.head, &next.roster)?;
        let mut change = Change::edit(record)?;
        self.install_group_epoch(&mut change, next)?;
        self.retain_group_transition(&mut change, transition)?;
        change.apply.record.phase = Phase::Active;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        self.save_group(change)
    }

    fn keep_scoped_room_invitation(&mut self, contact: db::contacts::ContextRef, offer: Signed<Offer>) -> Result<()> {
        let id = offer.data.genesis.data.group;
        if let Some(record) = self.repository.group_record(id)? {
            let repeated = self.scoped_incoming(&record)?.is_some_and(|known| known.contact == contact && known.offer == offer)
                || self.scoped_room_for(&record)?.as_ref().and_then(|state| state.pending())
                    .is_some_and(|known| known.contact == contact && known.offer == offer);
            if repeated {
                return Ok(());
            }
            ensure!(record.phase == Phase::Removed && record.debts.is_empty()
                && record.genesis == offer.data.genesis && offer.data.head.epoch >= record.head.epoch
                && record.local.as_ref().is_some_and(|leaf| leaf.data.id != offer.data.entrant
                    && !offer.data.roster.iter().any(|proof| proof.leaf() == leaf)),
                "A different invitation for this room is already present");
            let mut change = Change::edit(record)?;
            Self::finish_group_epoch(&mut change, offer.data.head);
            change.apply.record.phase = Phase::Invited;
            change.apply.record.local = None;
            change.apply.record.roster = group::Limited::new(offer.data.roster.iter().map(|proof| proof.leaf().clone()).collect())?;
            change.apply.secrets = SecretChange::Replace(Incoming { contact, offer, declined: false }.store()?);
            if change.apply.record.kind()? == Kind::Channel {
                change.channel.state = Some(channels::initial_channel(&change.apply.record)?);
            }
            return self.save_group(change);
        }
        ensure!(!self.repository.group_retired(id)? && self.repository.group_records()?.len() < store::RECORD_LIMIT,
            "Для нового приглашения нет свободной комнаты");
        let mut record = fresh(offer.data.genesis.clone(), offer.data.head);
        record.phase = Phase::Invited;
        record.roster = group::Limited::new(offer.data.roster.iter().map(|proof| proof.leaf().clone()).collect())?;
        let incoming = Incoming { contact, offer, declined: false };
        let mut change = Change::new(record);
        change.apply.secrets = SecretChange::Replace(incoming.store()?);
        if change.apply.record.kind()? == Kind::Channel {
            change.channel.state = Some(channels::initial_channel(&change.apply.record)?);
        }
        self.save_group(change)
    }
}
