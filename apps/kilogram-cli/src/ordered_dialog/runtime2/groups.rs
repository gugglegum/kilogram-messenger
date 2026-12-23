//! Owner-side group actions and durable delivery.
use super::{admission::Link2, groups_mls::WorkingMls, owner::Owner2, *};
use db::groups::{
    self as store, Application, Apply, Debt, EventHeader, Frontier, History, Pending, Phase, Position, Record,
    RequestReceipt, SecretChange, Seen,
};
use kilogram_protocol::channels_v1::{self as channel, Kind};
use kilogram_protocol::groups_v1::{
    self as group, Delivery, Head, Message, Packet, Payload, Peer, Signed,
};

mod receive;
mod view;
mod files;
mod forwarding;
mod channels;
mod revisions;
mod replies;
mod reactions;
mod scoped;
pub(in crate::ordered_dialog::runtime2) mod lost_member_probe;
mod lost_member_candidate;
mod lost_member_observed;
mod lost_member_stage;
pub(super) mod legacy_conversion;
mod lost_member_result;
mod lost_member_issuer_effect;
pub(in crate::ordered_dialog::runtime2) mod lost_member_result_authority;
pub(in crate::ordered_dialog::runtime2) mod lost_member_candidate_stage;
mod lost_member_holder;
pub(in crate::ordered_dialog::runtime2) mod lost_member_holder_pending;
pub(in crate::ordered_dialog::runtime2) mod lost_member_issuer_address;
pub(super) mod recovery_policy;
pub(super) mod recovery_routes;
pub(super) mod recovery_holder;
pub(super) mod recovery_candidate;
mod lost_member_start;
pub(super) mod recovery_reader;
pub(in crate::ordered_dialog::runtime2) mod recovery_resume;

#[cfg_attr(test, derive(Clone))]
struct PublicationGate {
    generation: u64,
    not_before: u64,
    expires: u64,
}

#[cfg_attr(test, derive(Clone))]
struct Change {
    apply: Apply,
    file: Option<db::group_attachments::Change>,
    channel: store::ChannelApply,
    publication_gate: Option<PublicationGate>,
}

impl Change {
    fn new(record: Record) -> Self {
        Self {
            file: None,
            channel: Default::default(),
            publication_gate: None,
            apply: Apply {
                before: None,
                record,
                secrets: SecretChange::Keep,
                history: vec![],
                abandoned: vec![],
                request: None,
                delivery: vec![],
                enqueue: vec![],
                discard: vec![],
                retain_transition: None,
                retire_transition: None,
            },
        }
    }

    fn edit(mut record: Record) -> Result<Self> {
        let revision = record.revision;
        record.revision = revision
            .checked_add(1)
            .context("Group revision exhausted")?;
        let mut next = Self::new(record);
        next.apply.before = Some(revision);
        Ok(next)
    }

    fn queue(
        &mut self,
        packet: Packet,
        peers: &[Peer],
        event: Option<Id>,
        membership: bool,
    ) -> Result<()> {
        self.queue_at(packet, peers, event, membership, None)
    }

    fn queue_with_deadline(
        &mut self, packet: Packet, peers: &[Peer], event: Option<Id>, membership: bool, expires: u64,
    ) -> Result<()> {
        self.queue_at(packet, peers, event, membership, Some(expires))
    }

    fn queue_at(
        &mut self, packet: Packet, peers: &[Peer], event: Option<Id>, membership: bool, deadline: Option<u64>,
    ) -> Result<()> {
        let wire_id = group::frame_id(&packet)?;
        let expires = match (deadline, &packet.data.payload) {
            (Some(expiry), Payload::Advance(_)) => expiry,
            (_, Payload::Invite(offer) | Payload::Readiness { invitation: offer }) => offer.data.expires,
            (_, Payload::Join { .. }) => {
                self.apply
                    .record
                    .pending
                    .as_ref()
                    .context("Group join deadline unavailable")?
                    .offer
                    .data
                    .expires
            }
            (_, Payload::ChannelPublication { header, .. }) => header.data.expires,
            _ => now()?
                .checked_add(group::DELIVERY_TTL)
                .context("Group delivery expiry")?,
        };
        let known_record = self
            .apply
            .record
            .debts
            .iter()
            .any(|debt| debt.wire_id == wire_id);
        for peer in peers {
            if self
                .apply
                .record
                .debts
                .iter()
                .any(|debt| debt.wire_id == wire_id && debt.target == *peer)
            {
                continue;
            }
            if !matches!(
                packet.data.payload,
                Payload::Leave { .. } | Payload::Removed { .. } | Payload::Closed(_)
            ) {
                ensure!(
                    self.apply.record.debts.len()
                        < store::DEBT_LIMIT - store::DEBT_TERMINAL_RESERVE,
                    "Групповая очередь заполнена"
                );
            }
            self.apply.record.debts.push(Debt {
                wire_id,
                target: *peer,
                head: packet.data.head,
                event,
                expires,
                membership,
                awaiting_parent: false,
            })?;
        }
        if !known_record {
            self.apply.enqueue.push(packet);
        }
        Ok(())
    }

    fn forget(&mut self, wire_id: Id) {
        if !self
            .apply
            .record
            .debts
            .iter()
            .any(|debt| debt.wire_id == wire_id)
        {
            self.apply.discard.push(wire_id);
        }
    }
}

fn fresh(genesis: Signed<group::Genesis>, head: Head) -> Record {
    Record::from_opening(genesis, head)
}

fn peer(credential: &wire::RootVerifiedCredential) -> Peer {
    Peer {
        account: *credential.certificate().account_id().as_bytes(),
        device: *credential.certificate().device_id().as_bytes(),
        certificate: credential.cert_ref(),
    }
}

impl Owner2 {
    fn group_clock_floor(&self, recorded: u64) -> u64 {
        recorded.max(
            self.clock_high_water
                .load(std::sync::atomic::Ordering::Acquire),
        )
    }

    fn group_self(&mut self) -> Result<Peer> {
        let account = self.repository.account_profile()?;
        ensure!(
            now()? >= self.group_clock_floor(account.wall_high_water),
            "ClockBlocked: часы раньше последней подтверждённой операции"
        );
        ensure!(
            !hooks::load()?.authority_read_failure,
            "AuthorityReadFailure: проверка полномочий устройства недоступна"
        );
        let credential = wire::RootVerifiedCredential::from_parts(
            kilogram_identity::DeviceCertificate::decode_and_verify(
                &account.enrollment.certificate,
            )?,
            kilogram_identity::AccountAuthoritySnapshot::decode_and_verify(
                &account.enrollment.authority,
            )?,
        )?;
        let own = peer(&credential);
        ensure!(
            own.device == *self.device.device_id().as_bytes(),
            "Group local identity"
        );
        Ok(own)
    }

    fn scoped_room_identity(&self, id: Id) -> Result<Option<super::scoped_rooms::RoomIdentity>> {
        let Some(record) = self.repository.group_record(id)? else { return Ok(None); };
        self.scoped_room_for(&record)
    }

    pub(super) fn scoped_room_for(&self, record: &Record) -> Result<Option<super::scoped_rooms::RoomIdentity>> {
        if !record.current_scoped()? { return Ok(None); }
        let id = record.id();
        let Some(raw) = self.repository.group_secrets(id)? else {
            ensure!(!matches!(record.phase, Phase::Active | Phase::Joining | Phase::Invited), "Scoped room identity is unavailable");
            return Ok(None);
        };
        if record.phase == Phase::Invited && super::scoped_rooms::Incoming::load(&raw)?.is_some() {
            return Ok(None);
        }
        if matches!(record.phase, Phase::Left | Phase::Removed | Phase::Closed | Phase::Retiring) {
            return super::scoped_rooms::terminal(&raw);
        }
        let identity = super::scoped_rooms::split(&raw)?.context("Missing scoped room snapshot")?.0;
        identity.check_record(record)?;
        Ok(Some(identity))
    }

    pub(in crate::ordered_dialog::runtime2) fn group_self_for(&mut self, record: &Record) -> Result<Peer> {
        let legacy = self.group_self()?;
        let Some(scoped) = self.scoped_room_for(record)? else {
            ensure!(!record.current_scoped()?, "Scoped room leaf awaits explicit confirmation");
            return Ok(legacy);
        };
        let local = scoped.local();
        ensure!(record.local.as_ref() == Some(local), "Scoped room local leaf changed");
        if record.phase == Phase::Active {
            scoped.verify_roster(record.kind()?, record.id(), record.creator(), &record.roster)?;
        }
        Ok(local.data.peer)
    }

    pub(in crate::ordered_dialog::runtime2) fn group_signer(&self, id: Id) -> Result<kilogram_identity::DeviceIdentity> {
        if let Some(scoped) = self.scoped_room_identity(id)? {
            return scoped.signer();
        }
        ensure!(self.repository.group_record(id)?.as_ref().map(Record::current_scoped)
            .transpose()?.is_none_or(|is_scoped| !is_scoped), "Scoped room signing identity is unavailable");
        Ok(kilogram_identity::DeviceIdentity::from_secret_bytes(self.device.secret_bytes()))
    }

    fn group_contact(&mut self, c: u8, live: bool) -> Result<Peer> {
        ensure!(
            c % 2 == 0,
            "Group traffic requires its primary contact context"
        );
        let (snapshot, current) = self.require(c, live)?;
        Ok(peer(&current.peers[usize::from(1 - snapshot.head.role)]))
    }

    pub(super) fn group_link(&mut self, link: &Link2) -> Result<Peer> {
        let (snapshot, current) = self.group_link_authority(link)?;
        Ok(peer(&current.peers[usize::from(1 - snapshot.head.role)]))
    }

    fn group_link_authority(&mut self, link: &Link2) -> Result<(db::RuntimeSnapshot, policy::Current2)> {
        let (snapshot, current) = self.file_link(link)?;
        ensure!(
            link.c % 2 == 0
                && self.leases[context_index(link.c)]
                    .as_ref()
                    .is_some_and(|lease| super::group_transfer::supports_groups(&lease.connection)),
            "Group link capability"
        );
        Ok((snapshot, current))
    }

    fn group_known(&mut self, expected: &[Peer]) -> Result<()> {
        self.known_audience(expected, None).map(|_| ())
    }

    fn known_audience(&mut self, expected: &[Peer], publisher: Option<Peer>) -> Result<PublicationGate> {
        let own = self.group_self()?;
        ensure!(expected.contains(&own) && publisher.is_none_or(|peer| expected.contains(&peer)),
            "Group roster excludes this device or publisher");
        let account = self.repository.account_profile()?;
        let mut not_before = account.wall_high_water;
        let mut expires = u64::MAX;
        let directory = account.directory;
        for wanted in expected.iter().filter(|candidate| {
            **candidate != own && publisher.is_none_or(|p| p == own || p == **candidate)
        }) {
            let (index, _) = directory
                .relationships
                .iter()
                .enumerate()
                .find(|(_, relation)| {
                    relation
                        .peer
                        .as_ref()
                        .is_some_and(|p| p.account == wanted.account)
                })
                .context("Сначала подтвердите личный контакт с каждым участником")?;
            let (snapshot, current) = self.require((index * 2) as u8, false)?;
            ensure!(*wanted == peer(&current.peers[usize::from(1 - snapshot.head.role)]),
                "Участник изменил устройство или разрешение");
            if publisher.is_some() {
                self.current_channel_support(&snapshot, &current)?;
            }
            let (start, end) = current.consent.interval();
            not_before = not_before.max(start).max(snapshot.profile.wall_high_water);
            expires = expires.min(end);
        }
        Ok(PublicationGate {
            generation: self.repository.generation(),
            not_before,
            expires,
        })
    }

    fn conversation_known(&mut self, record: &Record, expected: &[Peer]) -> Result<()> {
        let publisher = (record.kind()? == Kind::Channel).then_some(record.creator());
        self.room_audience(record, expected, publisher).map(|_| ())
    }

    fn room_audience(&mut self, record: &Record, expected: &[Peer], publisher: Option<Peer>) -> Result<PublicationGate> {
        let Some(identity) = self.scoped_room_for(record)? else { return self.known_audience(expected, publisher); };
        let own = self.group_self_for(record)?;
        ensure!(expected.contains(&own) && publisher.is_none_or(|peer| expected.contains(&peer)), "Scoped room audience excludes this device or publisher");
        let account = self.repository.account_profile()?;
        let mut not_before = account.wall_high_water;
        let mut expires = u64::MAX;
        for peer in expected.iter().filter(|candidate| **candidate != own && publisher.is_none_or(|p| p == own || p == **candidate)) {
            let (reference, deadline) = identity.carrier(peer.device).context("Сначала подтвердите связь с участником комнаты")?;
            let context = self.repository.resolve_context(reference)?.ordinal();
            let (snapshot, current) = self.require(context, false)?;
            ensure!(*peer == identity.carry(record, reference, current.peers.each_ref(), now()?)?, "Scoped room carrier changed");
            if publisher.is_some() { self.current_channel_support(&snapshot, &current)?; }
            let (start, end) = current.consent.interval();
            not_before = not_before.max(start).max(snapshot.profile.wall_high_water);
            expires = expires.min(end).min(deadline);
        }
        Ok(PublicationGate { generation: self.repository.generation(), not_before, expires })
    }

    pub(in crate::ordered_dialog::runtime2) fn room_peer_on(&mut self, record: &Record, context: u8, legacy_peer: Peer) -> Result<Option<Peer>> {
        let is_scoped = record.current_scoped()?;
        if is_scoped != db::scoped_context_index(context).is_some() {
            return Ok(None);
        }
        if !is_scoped {
            return Ok(Some(legacy_peer));
        }
        let Some(identity) = self.scoped_room_for(record)? else {
            return Ok(None);
        };
        let (snapshot, current) = self.require(context, true)?;
        let reference = snapshot.context_ref.context("Room carrier contact")?;
        if !identity.carries(reference) { return Ok(None); }
        Ok(Some(identity.carry(record, reference, current.peers.each_ref(), now()?)?))
    }

    fn room_context_for(&mut self, record: &Record, peer: Peer) -> Result<u8> {
        if let Some(identity) = self.scoped_room_for(record)? {
            let (reference, _) = identity.carrier(peer.device).context("Связь с участником комнаты требует подтверждения")?;
            let context = self.repository.resolve_context(reference)?.ordinal();
            let (_, current) = self.require(context, false)?;
            ensure!(identity.carry(record, reference, current.peers.each_ref(), now()?)? == peer, "Room carrier member changed");
            return Ok(context);
        }
        let account = self.repository.account_profile()?;
        let index = account.directory.relationships.iter().position(|relation| relation.peer.as_ref()
            .is_some_and(|pin| pin.account == peer.account)).context("Сначала подтвердите личный контакт с участником")?;
        Ok((index * 2) as u8)
    }

    pub(super) fn group_record_exact(&self, id: Id, head: Head) -> Result<Record> {
        let record = self
            .repository
            .group_record(id)?
            .context("Группа недоступна")?;
        ensure!(record.head == head, "Состав группы изменился");
        Ok(record)
    }

    fn save_group(&mut self, change: Change) -> Result<()> {
        self.save_group_publication(change, None)
    }

    fn save_group_publication(
        &mut self,
        change: Change,
        forward: Option<(u64, u64, Option<db::forwarding::RoomIntent>)>,
    ) -> Result<()> {
        use std::sync::atomic::Ordering;

        let permission = change.publication_gate;
        if forward.is_some() {
            ensure!(permission.is_some(), "Forwarding requires destination permission");
        }
        let forward_deadline = forward.as_ref().map(|(_, expires, _)| *expires);
        #[cfg(debug_assertions)]
        let publication_event = change.apply.request.as_ref().map(|request| request.event);
        let generation = permission
            .as_ref()
            .map_or_else(|| self.repository.generation(), |gate| gate.generation);
        let id = change.apply.record.id();
        let revoke = self.repository.group_record(id)?.is_some_and(|record| {
            record.head != change.apply.record.head || record.phase != change.apply.record.phase
                || record.roster != change.apply.record.roster || record.creator() != change.apply.record.creator()
        });
        let group = Box::new(change.apply);
        let kind = group.record.kind()?;
        ensure!(kind != Kind::Channel || group.request.is_none() || permission.is_some(),
            "Channel publication requires a captured commit gate");
        let operation = match (kind, change.file) {
            (Kind::Channel, file) => db::AccountOperation::Channel {
                group,
                file,
                channel: Box::new(change.channel),
            },
            (Kind::Group, Some(file)) => db::AccountOperation::GroupFileEvent { group, file },
            (Kind::Group, None) => db::AccountOperation::Groups(group),
        };
        // Owner serializes durable authority, relationship and roster changes.
        // The captured generation fences those facts. The wall and stop signal
        // can still change while the encrypted transaction is prepared.
        if revoke {
            self.stop_room_preparation(id);
            self.revoke_room_recovery_dispatches(id);
        }
        let mut gate = || {
            if let Some(permission) = &permission {
                #[cfg(debug_assertions)]
                hooks::checkpoint(
                    "channel-publication-commit",
                    None,
                    serde_json::json!({"event":publication_event.map(|event| hex(&event)),
                        "generation":generation, "expires":permission.expires}),
                ).map_err(|_| db::Error::PolicyRejected("Publication checkpoint unavailable"))?;
                if self.stop.load(Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("OwnerStopped"));
                }
                if hooks::load().map_or(true, |schedule| schedule.authority_read_failure) {
                    return Err(db::Error::PolicyRejected("AuthorityReadFailure"));
                }
                let wall = now().map_err(|_| db::Error::PolicyRejected("ClockBlocked"))?;
                if wall < self.clock_high_water.load(Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("ClockBlocked"));
                }
                if !(permission.not_before..permission.expires).contains(&wall) {
                    return Err(db::Error::PolicyRejected("ConsentExpired/NotYetValid"));
                }
                if forward_deadline.is_some_and(|expires| wall >= expires) {
                    return Err(db::Error::PolicyRejected("Forward preview expired"));
                }
            }
            Ok(())
        };
        let commit_id = shared_admin::random()?;
        let result = if let Some((revision, _, remember)) = forward {
            self.repository.commit_forward(generation, commit_id, db::forwarding::Commit::Room {
                revision,
                operation: Box::new(operation),
                remember,
            }, &mut gate)
        } else {
            self.repository.account_commit(generation, commit_id, operation, &mut gate)
        };
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
        }
        if revoke && (result.is_ok() || self.needs_reopen) {
            self.revoke_group_parts(id);
        }
        let report = result?;
        self.notification_effects(report.incoming, None);
        Ok(())
    }

    pub(super) fn archive_group(
        &mut self,
        id: Id,
        head: Head,
        revision: Option<u64>,
    ) -> Result<bool> {
        let Some(mut record) = self.repository.group_record(id)? else {
            ensure!(self.repository.group_retired(id)?, "Группа недоступна");
            return Ok(true);
        };
        ensure!(record.head == head, "Состав группы изменился");
        if self.repository.forwarding_enabled() {
            let slot = self.repository.forwarding_slot()?;
            let protected_room = match &slot.phase {
                db::forwarding::Phase::Prepared(prepared) if slot.file_reservation().is_some() =>
                    prepared.destination.room(),
                db::forwarding::Phase::Retiring { destination, .. } => destination.room(),
                _ => None,
            };
            ensure!(protected_room != Some(id), "Завершите подготовку пересылки перед архивированием");
        }
        let reclaim = revision.is_none();
        if !reclaim && record.phase == Phase::Retiring {
            if let Some(copy) = self.repository.group_file_copies()?.into_iter().find(|copy|
                copy.scope.group == id && matches!(copy.state, db::group_attachments::State::Retiring { cleanup_failed: true, .. }))
            {
                self.retire_group_file(id, copy.object, copy.revision)?;
            }
            return Ok(false);
        }
        ensure!(
            revision.is_none_or(|shown| shown == record.revision),
            "Архив изменился"
        );
        if reclaim && let Some(copy) = self.repository.group_file_copies()?.into_iter()
            .find(|copy| copy.scope.group == id)
        {
            if self.group_removal_in_progress(copy.object) {
                return Ok(false);
            }
            ensure!(!matches!(copy.state, db::group_attachments::State::Retiring { cleanup_failed: true, .. }),
                "Не удалось удалить локальную копию. Подтвердите повторную уборку архива");
            self.retire_group_file(id, copy.object, copy.revision)?;
            return Ok(false);
        }
        if !reclaim
            && matches!(record.phase, Phase::Removed | Phase::Closed)
            && (!record.debts.is_empty() || record.pending.is_some())
            && let Some(updated) = self.reconcile_group_deadlines(&record, now()?)?
        {
            record = updated;
        }
        ensure!(
            record.can_archive() && (record.phase == Phase::Retiring) == reclaim,
            "В архиве остались неподтверждённые операции"
        );
        let generation = self.repository.generation();
        let result = self.repository.account_commit(
            generation,
            shared_admin::random()?,
            db::AccountOperation::GroupArchive(db::groups::Archive {
                id,
                head,
                revision: record.revision,
                reclaim,
            }),
            &mut || Ok(()),
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
        }
        result?;
        if !reclaim {
            self.revoke_group_parts(id);
        }
        let reclaimed = reclaim && self.repository.group_record(id)?.is_none();
        if reclaimed {
            self.forget_group_io(id);
            self.group_chain_unavailable
                .retain(|(group, _)| *group != id);
        }
        Ok(reclaimed)
    }

    fn group_protect(&self, group: Id) -> Result<WorkingMls> {
        let raw = self
            .repository
            .group_secrets(group)?
            .context("Состояние MLS недоступно")?;
        let workspace = WorkingMls::restore(group, &raw)?;
        if let Some(identity) = workspace.scoped_identity().filter(|value| value.has_recovery_proofs()) {
            let record = self.repository.group_record(group)?.context("Saved room is unavailable")?;
            identity.check_record(&record)?;
        }
        Ok(workspace)
    }

    fn group_packet(&self, id: Id, head: Head, target: Id, payload: Payload) -> Result<Packet> {
        let kind = self.repository.group_record(id)?.map_or(Ok(Kind::Group), |record| record.kind())?;
        Ok(Signed::new(
            &self.group_signer(id)?,
            kind.frame(),
            Message {
                group: id,
                head,
                target,
                payload,
            },
            group::MAX_CONTROL,
        )?)
    }

    pub(super) fn create_group(&mut self, request: group::RequestId, title: String) -> Result<Id> {
        self.create_conversation(request, title, Kind::Group)
    }

    pub(super) fn create_channel(&mut self, request: group::RequestId, title: String) -> Result<Id> {
        ensure!(self.repository.channels_layout()?.upgrade.is_some(), "Каналы недоступны");
        self.create_conversation(request, title, Kind::Channel)
    }

    fn create_conversation(&mut self, request: group::RequestId, title: String, kind: Kind) -> Result<Id> {
        let own = self.group_self()?;
        let id_domain = match kind {
            Kind::Group => b"create-id".as_slice(),
            Kind::Channel => b"channels/1/create-id".as_slice(),
        };
        let id = group::digest(
            id_domain,
            &[own.device.as_slice(), request.as_slice()].concat(),
        );
        self.create_room_core(id, title, kind, own, None)
    }

    pub(super) fn create_scoped_room(
        &mut self, root_dir: &std::path::Path,
        request: group::RequestId, title: String, kind: Kind,
    ) -> Result<Id> {
        ensure!(request != [0; 16] && self.repository.scoped_identity_layout()?.upgrade.is_some(), "Контекстные комнаты недоступны");
        ensure!(kind != Kind::Channel || self.repository.channels_layout()?.upgrade.is_some(), "Каналы недоступны");
        self.group_self()?;
        let profile = self.repository.account_profile()?;
        let role = [u8::from(kind == Kind::Channel)];
        let id = group::digest(b"scoped-room/create/1", &[profile.claim.as_slice(), request.as_slice(), &role].concat());
        if let Some(record) = self.repository.group_record(id)? {
            ensure!(record.phase != Phase::Retiring && record.title() == title
                && record.kind()? == kind && self.scoped_room_identity(id)?.is_some(), "Идентификатор создания уже использован");
            return Ok(id);
        }
        let cert = kilogram_identity::DeviceCertificate::decode_and_verify(&profile.enrollment.certificate)?;
        let root = kilogram_identity::AccountRootState::load(root_dir)?;
        ensure!(root.account_id().as_bytes() == &profile.account && cert.device_id() == self.device.device_id(), "Scoped room profile changed");
        let device = super::owner_scoped::LocalScopedDevice::issue(&root, &cert, wire::ScopedIdentityScope {
            purpose: match kind { Kind::Group => wire::ScopedPurpose::Group, Kind::Channel => wire::ScopedPurpose::Channel },
            id,
            incarnation: shared_admin::random()?,
        })?;
        let own = group::scoped::peer(device.grant())?;
        self.create_room_core(id, title, kind, own, Some(device))
    }

    fn create_room_core(
        &mut self, id: Id, title: String, kind: Kind, own: Peer,
        scoped: Option<super::owner_scoped::LocalScopedDevice>,
    ) -> Result<Id> {
        if let Some(record) = self.repository.group_record(id)? {
            ensure!(
                record.phase != Phase::Retiring && record.title() == title,
                "Идентификатор создания уже использован"
            );
            return Ok(id);
        }
        ensure!(!self.repository.group_retired(id)?, "Этот архив уже удалён");
        ensure!(
            self.repository.group_records()?.len() < db::groups::RECORD_LIMIT,
            "Места для группы нет. Удалите завершённый архив"
        );
        ensure!(
            !title.is_empty() && title.len() <= 120 && !title.chars().any(char::is_control),
            "Название группы должно содержать от 1 до 120 байт"
        );
        let creates_scoped = scoped.is_some();
        let room_keys = scoped.as_ref().map(super::owner_scoped::LocalScopedDevice::room_keys).transpose()?;
        let signer = room_keys.as_ref().map(super::scoped_rooms::LocalKeys::signer).unwrap_or_else(||
            kilogram_identity::DeviceIdentity::from_secret_bytes(self.device.secret_bytes()));
        let genesis_domain = kind.genesis(creates_scoped);
        let genesis = Signed::new(
            &signer,
            genesis_domain,
            group::Genesis {
                group: id,
                title,
                creator: own,
            },
            1024,
        )?;
        let mut work = WorkingMls::empty(id);
        let member = if let Some(ref scoped) = scoped { scoped.grant().floor().scope.incarnation } else { shared_admin::random()? };
        let local = work.create_leaf_in(&signer, own, member, [0; 32], kind.leaf(true))?;
        if let (Some(device), Some(keys)) = (scoped, room_keys) {
            let proof = group::scoped::ScopedLeafProof::from_grant(kind, own, local.clone(), device.grant())?;
            work.set_scoped_identity(super::scoped_rooms::RoomIdentity::singleton(proof, keys)?)?;
        }
        let head = work.create(&local)?;
        let mut record = fresh(genesis, head);
        record.roster.push(local.clone())?;
        record.local = Some(local);
        record.phase = Phase::Active;
        let mut change = Change::new(record);
        if creates_scoped {
            let wall = now()?;
            change.publication_gate = Some(PublicationGate {
                generation: self.repository.generation(), not_before: wall, expires: u64::MAX,
            });
        }
        if kind == Kind::Channel {
            change.channel.state = Some(channels::initial_channel(&change.apply.record)?);
        }
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        self.save_group(change)?;
        Ok(id)
    }

    pub(super) fn invite_group(&mut self, id: Id, head: Head, selected: u8) -> Result<()> {
        let record = self.group_record_exact(id, head)?;
        if record.current_scoped()? {
            return self.invite_scoped_room(record, selected);
        }
        let own = self.group_self()?;
        ensure!(
            record.phase == Phase::Active
                && record.creator() == own
                && record.roster.len() < group::MEMBERS,
            "Только создатель может пригласить участника в свободное место"
        );
        let wall = now()?;
        ensure!(
            record
                .pending
                .as_ref()
                .is_none_or(|pending| pending.offer.data.expires <= wall),
            "Сначала дождитесь ответа на предыдущее приглашение"
        );
        let target = self.group_contact(selected, false)?;
        ensure!(
            !record
                .roster
                .iter()
                .any(|leaf| leaf.data.peer.account == target.account),
            "Собеседник уже в группе"
        );
        let members: Vec<_> = record.roster.iter().map(|leaf| leaf.data.peer).collect();
        let mut audience = members.clone();
        audience.push(target);
        let kind = record.kind()?;
        self.conversation_known(&record, &audience)?;
        self.require_channel_revision_audience(&record, &audience)?;
        let offer = Signed::new(
            &self.device,
            kind.invitation(),
            group::Invitation {
                id: shared_admin::random()?,
                genesis: record.opening()?.clone(),
                head,
                audience: group::Limited::new(audience)?,
                target,
                expires: now()?
                    .checked_add(group::INVITATION_TTL)
                    .context("Group invitation expiry")?,
            },
            group::MAX_CONTROL,
        )?;
        let mut change = Change::edit(record)?;
        change.apply.record.pending = Some(Pending {
            offer: offer.clone(),
            ready: group::Limited::new(vec![own.device])?,
            join: None,
        });
        change.queue(
            self.group_packet(id, head, target.device, Payload::Invite(offer.clone()))?,
            &[target],
            None,
            true,
        )?;
        for member in members.into_iter().filter(|peer| kind == Kind::Group && *peer != own) {
            let packet = self.group_packet(
                id,
                head,
                member.device,
                Payload::Readiness {
                    invitation: offer.clone(),
                },
            )?;
            change.queue(packet, &[member], None, true)?;
        }
        self.save_group(change)
    }

    pub(super) fn join_room(
        &mut self, root_dir: &std::path::Path,
        id: Id, head: Head, invitation: Id, accept: bool,
    ) -> Result<()> {
        let record = self.group_record_exact(id, head)?;
        if record.current_scoped()? {
            return self.join_scoped_room(root_dir, record, invitation, accept);
        }
        self.join_group(id, head, invitation, accept)
    }

    pub(super) fn join_group(
        &mut self,
        id: Id,
        head: Head,
        invitation: Id,
        accept: bool,
    ) -> Result<()> {
        let record = self.group_record_exact(id, head)?;
        let pending = record
            .pending
            .as_ref()
            .context("Приглашение больше недоступно")?;
        ensure!(
            pending.offer.data.id == invitation,
            "Приглашение изменилось"
        );
        if record.phase == Phase::Joining && accept {
            return Ok(());
        }
        ensure!(record.phase == Phase::Invited, "Приглашение уже обработано");
        let creator = record.origin.first_known_creator();
        let mut change = Change::edit(record)?;
        let pending = change
            .apply
            .record
            .pending
            .as_ref()
            .context("Приглашение отсутствует")?;
        if !accept {
            change.apply.record.pending = None;
            change.apply.record.phase = Phase::Closed;
            change.queue(
                self.group_packet(id, head, creator.device, Payload::Decline { invitation })?,
                &[creator],
                None,
                true,
            )?;
            return self.save_group(change);
        }
        ensure!(
            now()? < pending.offer.data.expires,
            "Срок приглашения истёк"
        );
        self.conversation_known(&change.apply.record, &pending.offer.data.audience)?;
        let kind = change.apply.record.kind()?;
        let work = WorkingMls::empty(id);
        let own = self.group_self()?;
        let leaf = work.create_leaf_in(&self.device, own, shared_admin::random()?, invitation, kind.leaf(false))?;
        let package = group::Limited::new(work.key_package(&leaf)?)?;
        let packet = self.group_packet(
            id,
            head,
            creator.device,
            Payload::Join {
                invitation,
                leaf: leaf.clone(),
                package,
            },
        )?;
        change.apply.record.phase = Phase::Joining;
        change.apply.record.local = Some(leaf);
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        change.queue(packet, &[creator], None, true)?;
        self.save_group(change)
    }

    pub(super) fn send_group(
        &mut self,
        id: Id,
        head: Head,
        request: group::RequestId,
        text: String,
    ) -> Result<Id> {
        self.send_group_application(id, head, request, replies::GroupText::Plain(text))
    }

    fn send_group_application(
        &mut self, id: Id, head: Head, request: group::RequestId, text: replies::GroupText,
    ) -> Result<Id> {
        self.plan_group_send(id, head, request, text, None)
    }

    fn plan_group_send(
        &mut self, id: Id, head: Head, request: group::RequestId, text: replies::GroupText,
        forward: Option<(u64, u64)>,
    ) -> Result<Id> {
        let record = self
            .repository
            .group_record(id)?
            .context("Группа недоступна")?;
        ensure!(record.kind()? == Kind::Group, "Публикации канала требуют намерение канала");
        ensure!(record.phase != Phase::Retiring, "Идёт удаление архива");
        let intent = text.digest(head)?;
        if let Some(receipt) = self.repository.group_request(id, request)? {
            ensure!(forward.is_none(), "Forward request already claimed");
            ensure!(
                receipt.intent == intent,
                "Идентификатор отправки уже связан с другим сообщением"
            );
            return Ok(receipt.event);
        }
        ensure!(
            record.head == head && record.phase == Phase::Active && record.roster.len() >= 2,
            "Для отправки нужен текущий состав группы"
        );
        ensure!(
            !text.body().trim().is_empty() && text.body().len() <= group::MAX_TEXT,
            "Сообщение пустое или слишком длинное"
        );
        ensure!(
            record.events.len() + record.gaps.len() < store::HISTORY_LIMIT,
            "Групповая история заполнена"
        );
        ensure!(
            record
                .debts
                .iter()
                .filter_map(|debt| debt.event)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                < 64,
            "Групповая очередь заполнена"
        );
        let identity = self.group_self_for(&record)?;
        let own = record
            .local
            .as_ref()
            .filter(|own| own.data.peer == identity)
            .context("Устройство не состоит в группе")?
            .clone();
        let recipients: Vec<_> = record
            .roster
            .iter()
            .filter(|leaf| **leaf != own)
            .map(|leaf| leaf.data.peer)
            .collect();
        let roster: Vec<_> = record.roster.iter().map(|leaf| leaf.data.peer).collect();
        let mut gate = self.room_audience(&record, &roster, None).map_err(|error| {
            anyhow::anyhow!("Групповая отправка требует действующих разрешений: {error:#}")
        })?;
        let reply = matches!(text, replies::GroupText::Reply(_));
        if let replies::GroupText::Reply(reply) = &text {
            self.room_reply_target(&record, record.head, reply.target, true)?
                .context("Исходное сообщение или его версия недоступны для ответа")?;
            self.reply_audience(&record, &roster, &mut gate)?;
        }
        let work = self.group_protect(id)?;
        let previous = record
            .frontier
            .iter()
            .find(|entry| entry.member == own.data.id);
        let seq = previous
            .map_or(0, |entry| entry.sequence)
            .checked_add(1)
            .context("Group sequence exhausted")?;
        let parents = group::Limited::new(
            record
                .frontier
                .iter()
                .filter(|entry| entry.member != own.data.id)
                .map(|entry| entry.event)
                .collect(),
        )?;
        let (event, payload) = match text {
            replies::GroupText::Plain(text) => {
                let event = Signed::new(
            &self.group_signer(id)?,
            group::EVENT,
            group::Event {
                group: id,
                head,
                member: own.data.id,
                request,
                sequence: seq,
                previous: previous.map(|entry| entry.event),
                parents,
                text,
            },
            group::MAX_APPLICATION,
                )?;
                let event_id = group::event_id(&event)?;
                let ciphertext = group::Limited::new(work.encrypt(&own, &event)?)?;
                (Application::Text(event), Payload::Text { event: event_id, ciphertext })
            }
            replies::GroupText::Reply(text) => {
                use kilogram_protocol::replies_v1 as reply;
                let event = Signed::new(&self.group_signer(id)?, reply::GROUP_EVENT, reply::Event {
                    group: id, head, member: own.data.id, request, sequence: seq,
                    previous: previous.map(|entry| entry.event), parents, text,
                }, group::MAX_APPLICATION)?;
                let event_id = reply::event_id(&event)?;
                let ciphertext = group::Limited::new(work.encrypt_reply(&own, &event)?)?;
                (Application::Reply(event), Payload::Reply { event: event_id, ciphertext })
            }
        };
        let event_id = event.id()?;
        let packet = self.group_packet(
            id,
            head,
            [0; 32],
            payload,
        )?;
        let scoped = record.current_scoped()?;
        let mut next = Change::edit(record)?;
        if scoped || reply || forward.is_some() { next.publication_gate = Some(gate); }
        let height = self
            .group_event_height(id, event.header())?
            .context("Исходная история группы неполна")?;
        store_event(
            &mut next,
            event_id,
            event,
            Some(height),
            group::Limited::new(
                recipients
                    .iter()
                    .map(|peer| (*peer, Delivery::Queued))
                    .collect(),
            )?,
        )?;
        next.apply.request = Some(RequestReceipt {
            id: request,
            intent,
            event: event_id,
        });
        next.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        next.queue(packet, &recipients, Some(event_id), false)?;
        self.save_group_publication(next, forward.map(|(revision, expires)| (revision, expires, None)))?;
        Ok(event_id)
    }

    fn group_event_height(&self, id: Id, event: EventHeader<'_>) -> Result<Option<u32>> {
        let mut high = 0u32;
        let mut ids = std::collections::BTreeSet::new();
        ensure!(
            event.sequence != 0 && (event.sequence == 1) == event.previous.is_none(),
            "Group event sequence"
        );
        for parent in event.previous.iter().chain(event.parents.iter()) {
            ensure!(ids.insert(*parent), "Repeated group event parent");
            let stored = self.repository.group_event(id, *parent)?;
            let Some(stored) = stored.filter(|stored| !stored.waiting) else {
                return Ok(None);
            };
            let stored_event = stored.event.header();
            ensure!(stored_event.head == event.head, "Cross-epoch group event parent");
            if event.previous == Some(*parent) {
                ensure!(
                    stored_event.member == event.member
                        && stored_event.sequence.checked_add(1) == Some(event.sequence),
                    "Group predecessor scope"
                );
            }
            high = high.max(stored.height);
        }
        Ok(Some(
            high.checked_add(1).context("Group causal order bound")?,
        ))
    }

    fn check_group_application_sequence(&self, record: &Record, event: EventHeader<'_>) -> Result<()> {
        ensure!(self.repository.group_sequence_at(event.group, event.head, event.member, event.sequence)?.is_none(),
            "Conflicting signed group event sequence");
        let previous = record.frontier.iter().find(|row| row.member == event.member).map_or(0, |row| row.sequence);
        ensure!(event.sequence > previous && event.sequence - previous <= 64, "Group author sequence window");
        Ok(())
    }
}

fn send_intent_digest(head: Head, text: &str) -> Id {
    group::digest(
        b"send-intent",
        &[head.id.as_slice(), text.as_bytes()].concat(),
    )
}

fn store_event(
    next: &mut Change,
    event_id: Id,
    event: Application,
    height: Option<u32>,
    deliveries: group::Limited<(Peer, Delivery), { group::MEMBERS }>,
) -> Result<()> {
    let record = &mut next.apply.record;
    let header = event.header();
    if let Some(height) = height {
        let entry = Position {
            epoch: header.head.epoch,
            height,
            event: event_id,
        };
        let position = record
            .events
            .binary_search(&entry)
            .err()
            .context("Group event already displayed")?;
        record.events.insert(position, entry)?;
        let frontier = Frontier {
            member: header.member,
            sequence: header.sequence,
            event: event_id,
        };
        if let Some(previous) = record
            .frontier
            .iter_mut()
            .find(|entry| entry.member == header.member)
        {
            ensure!(
                previous.sequence < header.sequence
                    && header.previous == Some(previous.event),
                "Group author frontier mismatch"
            );
            *previous = frontier;
        } else {
            record.frontier.push(frontier)?;
        }
        next.apply.history.push(History {
            event,
            height,
            waiting: false,
            deliveries,
        });
    } else {
        record.gaps.push(event_id)?;
        next.apply.history.push(History {
            event,
            height: 0,
            waiting: true,
            deliveries,
        });
    }
    Ok(())
}
