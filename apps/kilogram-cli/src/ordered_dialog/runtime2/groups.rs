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
mod channels;
mod revisions;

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
        let wire_id = group::frame_id(&packet)?;
        let expires = match &packet.data.payload {
            Payload::Invite(offer) | Payload::Readiness { invitation: offer } => offer.data.expires,
            Payload::Join { .. } => {
                self.apply
                    .record
                    .pending
                    .as_ref()
                    .context("Group join deadline unavailable")?
                    .offer
                    .data
                    .expires
            }
            Payload::ChannelPublication { header, .. } => header.data.expires,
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
    Record {
        genesis,
        head,
        revision: 1,
        roster: Default::default(),
        local: None,
        phase: Phase::Invited,
        pending: None,
        frontier: Default::default(),
        events: Default::default(),
        gaps: Default::default(),
        debts: Default::default(),
        seen: Default::default(),
        transitions: Default::default(),
        closure: None,
        conflict: None,
        unconfirmed: 0,
    }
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

    fn group_contact(&mut self, c: u8, live: bool) -> Result<Peer> {
        ensure!(
            c % 2 == 0,
            "Group traffic requires its primary contact context"
        );
        let (snapshot, current) = self.require(c, live)?;
        Ok(peer(&current.peers[usize::from(1 - snapshot.head.role)]))
    }

    pub(super) fn group_link(&mut self, link: &Link2) -> Result<Peer> {
        let (snapshot, current) = self.file_link(link)?;
        ensure!(
            link.c % 2 == 0
                && self.leases[usize::from(link.c)]
                    .as_ref()
                    .is_some_and(|lease| super::group_transfer::supports_groups(&lease.connection)),
            "Group link capability"
        );
        Ok(peer(&current.peers[usize::from(1 - snapshot.head.role)]))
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
        let publisher = (record.kind()? == Kind::Channel).then_some(record.genesis.data.creator);
        self.known_audience(expected, publisher).map(|_| ())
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
        use std::sync::atomic::Ordering;

        let permission = change.publication_gate;
        #[cfg(debug_assertions)]
        let publication_event = change.apply.request.as_ref().map(|request| request.event);
        let generation = permission
            .as_ref()
            .map_or_else(|| self.repository.generation(), |gate| gate.generation);
        let id = change.apply.record.id();
        let revoke = self.repository.group_record(id)?.is_some_and(|record| {
            record.head != change.apply.record.head || record.phase != change.apply.record.phase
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
            }
            Ok(())
        };
        let result = self.repository.account_commit(
            generation,
            shared_admin::random()?,
            operation,
            &mut gate,
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
        }
        if revoke && (result.is_ok() || self.needs_reopen) {
            self.revoke_group_parts(id);
        }
        result?;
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
        WorkingMls::restore(group, &raw)
    }

    fn group_packet(&self, id: Id, head: Head, target: Id, payload: Payload) -> Result<Packet> {
        let kind = self.repository.group_record(id)?.map_or(Ok(Kind::Group), |record| record.kind())?;
        Ok(Signed::new(
            &self.device,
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
        let (id_domain, genesis_domain) = match kind {
            Kind::Group => (b"create-id".as_slice(), group::GENESIS),
            Kind::Channel => (b"channels/1/create-id".as_slice(), channel::GENESIS),
        };
        let id = group::digest(
            id_domain,
            &[own.device.as_slice(), request.as_slice()].concat(),
        );
        if let Some(record) = self.repository.group_record(id)? {
            ensure!(
                record.phase != Phase::Retiring && record.genesis.data.title == title,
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
        let genesis = Signed::new(
            &self.device,
            genesis_domain,
            group::Genesis {
                group: id,
                title,
                creator: own,
            },
            1024,
        )?;
        let work = WorkingMls::empty(id);
        let local = work.create_leaf_in(&self.device, own, shared_admin::random()?, [0; 32], kind.leaf(true))?;
        let head = work.create(&local)?;
        let mut record = fresh(genesis, head);
        record.roster.push(local.clone())?;
        record.local = Some(local);
        record.phase = Phase::Active;
        let mut change = Change::new(record);
        if kind == Kind::Channel {
            change.channel.state = Some(channels::initial_channel(&change.apply.record)?);
        }
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        self.save_group(change)?;
        Ok(id)
    }

    pub(super) fn invite_group(&mut self, id: Id, head: Head, selected: u8) -> Result<()> {
        let record = self.group_record_exact(id, head)?;
        let own = self.group_self()?;
        ensure!(
            record.phase == Phase::Active
                && record.genesis.data.creator == own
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
                genesis: record.genesis.clone(),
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
        let creator = record.genesis.data.creator;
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
        let record = self
            .repository
            .group_record(id)?
            .context("Группа недоступна")?;
        ensure!(record.kind()? == Kind::Group, "Публикации канала требуют намерение канала");
        ensure!(record.phase != Phase::Retiring, "Идёт удаление архива");
        let intent = send_intent_digest(head, &text);
        if let Some(receipt) = self.repository.group_request(id, request)? {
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
            !text.trim().is_empty() && text.len() <= group::MAX_TEXT,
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
        let identity = self.group_self()?;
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
        self.group_known(&roster).map_err(|error| {
            anyhow::anyhow!("Групповая отправка требует действующих разрешений: {error:#}")
        })?;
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
        let event = Signed::new(
            &self.device,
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
        let packet = self.group_packet(
            id,
            head,
            [0; 32],
            Payload::Text {
                event: event_id,
                ciphertext,
            },
        )?;
        let mut next = Change::edit(record)?;
        let event = Application::Text(event);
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
        self.save_group(next)?;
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
