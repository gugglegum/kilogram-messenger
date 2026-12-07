use super::*;
use channel::{Audience, ContentIntent, PublicationHeader, PublicationIntent, PublicationKind};
use db::group_attachments::{Change as FileChange, FileRecord, Intent, State as FileState};
use kilogram_protocol::group_files_v1::{self as file, GroupFileScope};
use store::{ChannelEpoch, ChannelState};

pub(super) fn initial_channel(record: &Record) -> Result<ChannelState> {
    let genesis = group::encode(&record.genesis, 1024)?;
    Ok(ChannelState {
        membership: group::digest(channel::GENESIS, &genesis),
        cursors: Default::default(),
        intents: Default::default(),
        skipped: 0,
    })
}

fn decision_id(decision: &group::Decision) -> Result<Id> {
    Ok(group::digest(
        b"channels/1/decision",
        &group::encode(decision, group::MAX_CONTROL)?,
    ))
}

fn check_next(epoch: &ChannelEpoch, position: &channel::Position) -> Result<()> {
    ensure!(
        position.sequence as usize == epoch.positions.len() + 1
            && position.previous == epoch.positions.last().map(|previous| previous.event)
            && epoch.prefix.as_ref().is_none_or(|prefix| {
                prefix.data.positions.get(epoch.positions.len()) == Some(position)
            }),
        "Требуется предыдущая публикация канала"
    );
    Ok(())
}

fn text_intent(
    record: &Record,
    audience: Audience,
    request: group::RequestId,
    stamp: Id,
    text: &str,
) -> Result<PublicationIntent> {
    let local = record
        .local
        .as_ref()
        .filter(|leaf| leaf.data.peer == record.genesis.data.creator)
        .context("Публиковать может только издатель")?;
    Ok(PublicationIntent {
        channel: record.id(),
        publisher_leaf: local.data.id,
        audience,
        request,
        content: ContentIntent::Text {
            draft_stamp: stamp,
            body_digest: group::digest(channel::PUBLICATION, text.as_bytes()),
        },
    })
}

impl Owner2 {
    pub(super) fn channel_state(&self, record: &Record) -> Result<ChannelState> {
        self.repository
            .channel_state(record.id())?
            .context("Protected channel state missing")
    }

    pub(super) fn channel_audience(&self, record: &Record) -> Result<Audience> {
        Ok(Audience::new(
            self.channel_state(record)?.membership,
            &record.roster,
        )?)
    }

    fn change_channel_intent(
        &mut self,
        intent: PublicationIntent,
        file: Option<Intent>,
        cancel: bool,
    ) -> Result<()> {
        let generation = self.repository.generation();
        let result = self.repository.account_commit(
            generation,
            shared_admin::random()?,
            db::AccountOperation::ChannelIntent {
                intent,
                file,
                cancel,
            },
            &mut || Ok(()),
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
        }
        result?;
        Ok(())
    }

    pub(super) fn set_channel_membership(
        &self,
        change: &mut Change,
        transition: &Signed<group::Transition>,
    ) -> Result<()> {
        if change.apply.record.kind()? != Kind::Channel {
            return Ok(());
        }
        let record = &change.apply.record;
        let mut windows = self.repository.channel_windows(record.id())?;
        let count = windows.len();
        windows.retain(|window| {
            record.roster.iter().any(|leaf| leaf.data.id == window.reader_leaf)
                && record.local.as_ref().is_none_or(|leaf| leaf.data.id != window.reader_leaf)
        });
        if windows.len() != count {
            change.channel.windows = Some(windows);
        }
        if transition.data.change == group::Change::ChannelRotate {
            return Ok(());
        }
        let mut state = self.channel_state(record)?;
        state.membership = decision_id(&group::Decision::Commit(transition.clone()))?;
        state.cursors.retain(|cursor| {
            record
                .roster
                .iter()
                .any(|leaf| leaf.data.id == cursor.reader_leaf)
        });
        change.channel.state = Some(state);
        Ok(())
    }

    pub(super) fn seal_channel_epoch(
        &self,
        change: &mut Change,
        decision: &group::Decision,
    ) -> Result<()> {
        let record = &change.apply.record;
        if record.kind()? != Kind::Channel {
            return Ok(());
        }
        let parent = decision.parent();
        ensure!(record.head == parent, "Channel epoch prefix parent");
        let mut epoch = self.repository.channel_epoch(record.id(), parent)?;
        ensure!(epoch.prefix.is_none(), "Channel epoch is already closed");
        let prefix = channel::EpochPrefix {
            channel: record.id(),
            parent,
            decision: decision_id(decision)?,
            positions: epoch.positions.clone(),
        };
        epoch.prefix = Some(Signed::new(
            &self.group_signer(record.id())?,
            channel::PREFIX,
            prefix,
            channel::PREFIX_LIMIT,
        )?);
        change.channel.epochs.push(epoch)?;
        Ok(())
    }

    pub(super) fn channel_can_install(
        &self,
        change: &mut Change,
        decision: &group::Decision,
    ) -> Result<bool> {
        let record = &change.apply.record;
        if record.kind()? != Kind::Channel || record.phase == Phase::Left {
            return Ok(true);
        }
        let mut epoch = self
            .repository
            .channel_epoch(record.id(), decision.parent())?;
        let id = decision_id(decision)?;
        if let Some(known) = &epoch.waiting_decision
            && known != decision
        {
            ensure!(
                known.previous_roster() == decision.previous_roster()
                    && known.previous_roster() == &record.roster,
                "Channel decisions disagree on the predecessor"
            );
            change.apply.record.phase = Phase::Conflict;
            change.apply.record.conflict = Some(decision.clone());
            return Ok(false);
        }
        let complete = epoch.prefix.as_ref().is_some_and(|prefix| {
            prefix.data.decision == id && prefix.data.positions == epoch.positions
        });
        if !complete && epoch.waiting_decision.is_none() {
            epoch.waiting_decision = Some(decision.clone());
            change.channel.epochs.push(epoch)?;
        }
        Ok(complete)
    }

    pub(in crate::ordered_dialog::runtime2) fn publish_channel_text(
        &mut self,
        id: Id,
        audience: Audience,
        request: group::RequestId,
        draft_stamp: Id,
        text: String,
    ) -> Result<Id> {
        self.plan_channel_text(id, audience, request, draft_stamp, text, None)
    }

    pub(super) fn plan_channel_text(
        &mut self, id: Id, audience: Audience, request: group::RequestId, draft_stamp: Id, text: String,
        forward: Option<(u64, u64)>,
    ) -> Result<Id> {
        let record = self
            .repository
            .group_record(id)?
            .context("Канал недоступен")?;
        ensure!(
            record.kind()? == Kind::Channel && record.phase != Phase::Retiring,
            "Канал недоступен"
        );
        let local = record
            .local
            .as_ref()
            .filter(|leaf| leaf.data.peer == record.genesis.data.creator)
            .context("Публиковать может только издатель")?
            .clone();
        let intent = text_intent(&record, audience, request, draft_stamp, &text)?;
        let intent_digest = intent.digest()?;
        if let Some(receipt) = self.repository.group_request(id, request)? {
            ensure!(forward.is_none(), "Forward request already claimed");
            ensure!(
                receipt.intent == intent_digest,
                "Идентификатор публикации уже использован"
            );
            return Ok(receipt.event);
        }
        ensure!(
            !text.trim().is_empty() && text.len() <= group::MAX_TEXT,
            "Публикация пуста или слишком длинна"
        );
        let forward = if let Some((revision, expires)) = forward {
            Some((revision, expires, Some(db::forwarding::RoomIntent::Channel(intent, None))))
        } else {
            self.remember_channel_publication(&record, intent, None)?;
            None
        };
        let (mut change, work, mut epoch, recipients) =
            self.begin_channel_publish(record, audience, &local)?;
        let (sequence, previous) = next_position(&epoch)?;
        let event = Signed::new(
            &self.group_signer(id)?,
            channel::PUBLICATION,
            group::Event {
                group: id,
                head: epoch.head,
                member: local.data.id,
                request,
                sequence,
                previous,
                parents: Default::default(),
                text,
            },
            group::MAX_APPLICATION,
        )?;
        let ciphertext = work.encrypt(&local, &event)?;
        let event = Application::Text(event);
        let event_id = self.finish_channel_publish(
            &mut change,
            &mut epoch,
            &work,
            audience,
            intent_digest,
            event,
            ciphertext,
            &recipients,
            PublicationKind::Text,
        )?;
        self.save_group_publication(change, forward)?;
        Ok(event_id)
    }

    pub(in crate::ordered_dialog::runtime2) fn channel_text_request(
        &self,
        id: Id,
        audience: Audience,
        request: group::RequestId,
        stamp: Id,
        text: &str,
    ) -> Result<Option<Id>> {
        let record = self
            .repository
            .group_record(id)?
            .context("Канал недоступен")?;
        ensure!(
            record.kind()? == Kind::Channel && record.phase != Phase::Retiring,
            "Канал недоступен"
        );
        let intent = text_intent(&record, audience, request, stamp, text)?.digest()?;
        let Some(receipt) = self.repository.group_request(id, request)? else {
            return Ok(None);
        };
        ensure!(
            receipt.intent == intent,
            "Идентификатор публикации уже использован"
        );
        Ok(Some(receipt.event))
    }

    pub(in crate::ordered_dialog::runtime2) fn channel_reply_request(
        &self, id: Id, audience: Audience, request: group::RequestId, stamp: Id,
        text: &kilogram_protocol::replies_v1::Text,
    ) -> Result<Option<Id>> {
        use kilogram_protocol::replies_v1 as replies;
        let Some(receipt) = self.repository.group_request(id, request)? else { return Ok(None); };
        let original = self.repository.channel_original_intent(id, request)?.context("Намерение ответа недоступно")?;
        let content = ContentIntent::Reply { draft_stamp: stamp, body_digest: group::digest(replies::CHANNEL_EVENT, &text.encode()?) };
        ensure!(original.audience == audience && original.channel == id && original.request == request
            && original.content == content && original.digest()? == receipt.intent,
            "Идентификатор ответа уже связан с другим запросом");
        Ok(Some(receipt.event))
    }

    pub(in crate::ordered_dialog::runtime2) fn cancel_channel_reply(
        &mut self, record: &Record, audience: Audience, request: group::RequestId, stamp: Id,
        text: &kilogram_protocol::replies_v1::Text,
    ) -> Result<()> {
        if let Some(saved) = self.channel_state(record)?.intents.into_iter().find(|entry| entry.request == request) {
            let content = ContentIntent::Reply { draft_stamp: stamp,
                body_digest: group::digest(kilogram_protocol::replies_v1::CHANNEL_EVENT, &text.encode()?) };
            ensure!(saved.audience == audience && saved.content == content, "Идентификатор ответа уже связан с другим запросом");
            self.change_channel_intent(saved.clone(), None, true)?;
        }
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn publish_channel_reply(
        &mut self, id: Id, audience: Audience, request: group::RequestId, stamp: Id,
        text: kilogram_protocol::replies_v1::Text,
    ) -> Result<Id> {
        use kilogram_protocol::replies_v1 as replies;
        if let Some(event) = self.channel_reply_request(id, audience, request, stamp, &text)? {
            return Ok(event);
        }
        let record = self.repository.group_record(id)?.context("Канал недоступен")?;
        let local = record.local.as_ref().filter(|leaf| leaf.data.peer == record.genesis.data.creator)
            .context("Публиковать может только издатель")?.clone();
        ensure!(record.kind()? == Kind::Channel && record.phase == Phase::Active
            && self.channel_audience(&record)? == audience, "Состав канала изменился");
        self.room_reply_target(&record, record.head, text.target, true)?
            .context("Исходное сообщение или его версия недоступны для ответа")?;
        let roster: Vec<_> = record.roster.iter().map(|leaf| leaf.data.peer).collect();
        let mut reply_gate = self.room_audience(&record, &roster, Some(local.data.peer))?;
        self.reply_audience(&record, &roster, &mut reply_gate)?;
        let intent = PublicationIntent {
            channel: id, publisher_leaf: local.data.id, audience, request,
            content: ContentIntent::Reply { draft_stamp: stamp, body_digest: group::digest(replies::CHANNEL_EVENT, &text.encode()?) },
        };
        let digest = intent.digest()?;
        self.remember_channel_publication(&record, intent, None)?;
        let (mut change, work, mut epoch, peers) = self.begin_channel_publish(record, audience, &local)?;
        if let Some(gate) = &mut change.publication_gate {
            gate.expires = gate.expires.min(reply_gate.expires);
            gate.not_before = gate.not_before.max(reply_gate.not_before);
        }
        let (sequence, previous) = next_position(&epoch)?;
        let signed = Signed::new(&self.group_signer(id)?, replies::CHANNEL_EVENT, replies::Event {
            group: id, head: epoch.head, member: local.data.id, request, sequence,
            previous, parents: Default::default(), text,
        }, group::MAX_APPLICATION)?;
        let ciphertext = work.encrypt_reply(&local, &signed)?;
        let event = self.finish_channel_publish(&mut change, &mut epoch, &work, audience, digest,
            Application::Reply(signed), ciphertext, &peers, PublicationKind::Reply)?;
        self.save_group(change)?;
        Ok(event)
    }

    pub(super) fn publish_channel_revision(
        &mut self,
        record: Record,
        local: &Signed<group::Leaf>,
        revision: kilogram_protocol::revisions_v1::Revision,
        audience: Audience,
        reply_revision: bool,
        prior_gate: PublicationGate,
    ) -> Result<Id> {
        use kilogram_protocol::revisions_v1 as revisions;
        let publication = PublicationIntent {
            channel: record.id(),
            publisher_leaf: local.data.id,
            audience,
            request: revision.request,
            content: if reply_revision { ContentIntent::ReplyRevision { intent: revision.intent()? } }
                else { ContentIntent::Revision { intent: revision.intent()? } },
        };
        let digest = publication.digest()?;
        self.remember_channel_publication(&record, publication, None)?;
        let (mut change, work, mut epoch, peers) = self.begin_channel_publish(record, audience, local)?;
        if let Some(gate) = &mut change.publication_gate {
            gate.expires = gate.expires.min(prior_gate.expires);
            gate.not_before = gate.not_before.max(prior_gate.not_before);
        }
        let (sequence, previous) = next_position(&epoch)?;
        let domain = if reply_revision { kilogram_protocol::replies_v1::CHANNEL_REVISION } else { revisions::CHANNEL_EVENT };
        let signed = Signed::new(&self.group_signer(change.apply.record.id())?, domain, revisions::Event {
            group: change.apply.record.id(), head: epoch.head, member: local.data.id,
            sequence, previous, parents: Default::default(), revision,
        }, group::MAX_APPLICATION)?;
        let ciphertext = work.encrypt_revision(local, &signed)?;
        let (application, kind) = if reply_revision { (Application::ReplyRevision(signed), PublicationKind::ReplyRevision) }
            else { (Application::Revision(signed), PublicationKind::Revision) };
        let event = self.finish_channel_publish(
            &mut change, &mut epoch, &work, audience, digest,
            application, ciphertext, &peers, kind,
        )?;
        self.save_group(change)?;
        Ok(event)
    }

    pub(in crate::ordered_dialog::runtime2) fn cancel_channel_text(
        &mut self,
        id: Id,
        audience: Audience,
        request: group::RequestId,
        stamp: Id,
        text: &str,
    ) -> Result<()> {
        let record = self
            .repository
            .group_record(id)?
            .context("Канал недоступен")?;
        let intent = text_intent(&record, audience, request, stamp, text)?;
        if self.channel_state(&record)?.intents.contains(&intent) {
            self.change_channel_intent(intent, None, true)?;
        }
        Ok(())
    }

    pub(super) fn cancel_channel_revision(&mut self, record: &Record, revision: &kilogram_protocol::revisions_v1::Revision) -> Result<()> {
        if let Some(saved) = self.channel_state(record)?.intents.iter().find(|intent|intent.request == revision.request).cloned() {
            let digest = revision.intent()?;
            let same = matches!(saved.content, ContentIntent::Revision { intent } | ContentIntent::ReplyRevision { intent } if intent == digest);
            ensure!(Some(saved.audience) == revision.audience && same,
                "Идентификатор редакции уже связан с другим запросом");
            self.change_channel_intent(saved, None, true)?;
        }
        Ok(())
    }

    pub(super) fn cancel_channel_file(&mut self, record: &Record, file: Intent) -> Result<()> {
        let intent = self
            .channel_state(record)?
            .intents
            .iter()
            .find(|intent| channel_file_intent_matches(intent, file))
            .cloned()
            .context("Исходное намерение файла недоступно")?;
        self.change_channel_intent(intent, Some(file), true)
    }

    fn remember_channel_publication(
        &mut self,
        record: &Record,
        intent: PublicationIntent,
        file: Option<Intent>,
    ) -> Result<()> {
        ensure!(
            record.phase == Phase::Active
                && record.roster.len() >= 2
                && self.channel_audience(record)? == intent.audience,
            "Состав канала изменился. Подтвердите новый состав"
        );
        ensure!(
            self.group_self_for(record)? == record.genesis.data.creator,
            "Издатель канала недоступен"
        );
        let roster: Vec<_> = record.roster.iter().map(|leaf| leaf.data.peer).collect();
        self.conversation_known(record, &roster)?;
        let state = self.channel_state(record)?;
        if let Some(pending) = state
            .intents
            .iter()
            .find(|pending| pending.request == intent.request)
        {
            ensure!(
                *pending == intent,
                "Идентификатор публикации уже использован"
            );
        } else {
            self.change_channel_intent(intent, file, false)?;
        }
        Ok(())
    }

    pub(super) fn publish_channel_file(
        &mut self, record: Record, intent: Intent, forward: Option<(u64, u64)>,
    ) -> Result<Id> {
        let local = record
            .local
            .as_ref()
            .filter(|leaf| leaf.data.peer == record.genesis.data.creator)
            .context("Публиковать может только издатель")?
            .clone();
        let (scope, recipients) = self.group_file_scope(intent.group, record.head)?;
        let copy = self.group_copy(intent.group, intent.object)?;
        ensure!(
            copy.scope == scope
                && scope.origin == intent.head
                && copy.state == FileState::Ready
                && copy.revision == intent.revision,
            "Состав канала или подготовленная копия изменились"
        );
        let prepared = self
            .repository
            .group_file_draft(copy.object)?
            .context("Подготовленная копия недоступна")?;
        let descriptor = prepared.descriptor()?;
        ensure!(
            prepared.audience == recipients && descriptor.scope == scope,
            "Исходная копия изменилась"
        );
        let audience = self.channel_audience(&record)?;
        let publication = PublicationIntent {
            channel: record.id(),
            publisher_leaf: local.data.id,
            audience,
            request: intent.request,
            content: ContentIntent::File {
                object: intent.object,
                revision: intent.revision,
                descriptor_digest: descriptor.digest()?,
            },
        };
        let digest = publication.digest()?;
        let forward = if let Some((revision, expires)) = forward {
            Some((revision, expires, Some(db::forwarding::RoomIntent::Channel(publication, Some(intent)))))
        } else {
            self.remember_channel_publication(&record, publication, Some(intent))?;
            None
        };
        let (mut change, work, mut epoch, peers) =
            self.begin_channel_publish(record, audience, &local)?;
        let (sequence, previous) = next_position(&epoch)?;
        let signed = file::FileEvent {
            scope: GroupFileScope {
                origin: epoch.head,
                ..scope
            },
            request: intent.request,
            sequence,
            previous,
            parents: Default::default(),
            descriptor: descriptor.digest()?,
        }
        .sign_channel(&self.group_signer(change.apply.record.id())?)?;
        let ciphertext = work.encrypt_file(&local, &signed, &descriptor)?;
        let event = self.finish_channel_publish(
            &mut change,
            &mut epoch,
            &work,
            audience,
            digest,
            Application::File(signed),
            ciphertext,
            &peers,
            PublicationKind::File,
        )?;
        change.file = Some(FileChange::Publish { intent, event });
        self.save_group_publication(change, forward)?;
        Ok(event)
    }

    fn begin_channel_publish(
        &mut self,
        record: Record,
        audience: Audience,
        local: &Signed<group::Leaf>,
    ) -> Result<(Change, WorkingMls, ChannelEpoch, Vec<Peer>)> {
        ensure!(
            record.phase == Phase::Active
                && record.roster.len() >= 2
                && self.channel_audience(&record)? == audience,
            "Состав канала изменился. Подтвердите новый состав"
        );
        ensure!(
            self.group_self_for(&record)? == local.data.peer,
            "Издатель канала недоступен"
        );
        ensure!(
            record.events.len() < store::HISTORY_LIMIT,
            "История канала заполнена"
        );
        ensure!(
            record
                .debts
                .iter()
                .filter_map(|debt| debt.event)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                < channel::EPOCH_PUBLICATIONS,
            "Очередь канала заполнена"
        );
        let roster: Vec<_> = record.roster.iter().map(|leaf| leaf.data.peer).collect();
        let publication_gate = self.room_audience(&record, &roster, Some(local.data.peer))?;
        let recipients: Vec<_> = roster
            .into_iter()
            .filter(|peer| *peer != local.data.peer)
            .collect();
        let work = self.group_protect(record.id())?;
        let epoch = self.repository.channel_epoch(record.id(), record.head)?;
        let mut change = Change::edit(record)?;
        change.publication_gate = Some(publication_gate);
        if epoch.positions.len() == channel::EPOCH_PUBLICATIONS {
            let record = &change.apply.record;
            let id = record.id();
            let parent = record.head;
            let (head, commit) = work.rotate(local, parent, &record.roster)?;
            let transition = Signed::new(
                &self.group_signer(id)?,
                channel::ADVANCE,
                group::Transition {
                    group: id,
                    parent,
                    head,
                    commit: group::Limited::new(commit)?,
                    previous_roster: record.roster.clone(),
                    roster: record.roster.clone(),
                    change: group::Change::ChannelRotate,
                },
                group::MAX_CONTROL,
            )?;
            self.seal_channel_epoch(&mut change, &group::Decision::Commit(transition.clone()))?;
            self.install_group_epoch(&mut change, &transition.data)?;
            let packet =
                self.group_packet(id, parent, [0; 32], Payload::Advance(transition.clone()))?;
            change.queue(packet, &recipients, None, true)?;
            self.retain_group_transition(&mut change, transition)?;
            return Ok((change, work, ChannelEpoch::new(head), recipients));
        }
        Ok((change, work, epoch, recipients))
    }

    fn finish_channel_publish(
        &self,
        change: &mut Change,
        epoch: &mut ChannelEpoch,
        work: &WorkingMls,
        audience: Audience,
        intent: Id,
        event: Application,
        ciphertext: Vec<u8>,
        recipients: &[Peer],
        kind: PublicationKind,
    ) -> Result<Id> {
        let event_id = event.id()?;
        let stamp = event.header();
        let (sequence, previous) = next_position(epoch)?;
        ensure!(
            stamp.head == epoch.head && stamp.sequence == sequence && stamp.previous == previous,
            "Channel publication does not match the next position"
        );
        let issued = now()?;
        let header = Signed::new(
            &self.group_signer(stamp.group)?,
            channel::HEADER,
            PublicationHeader {
                channel: stamp.group,
                head: stamp.head,
                publisher_leaf: stamp.member,
                audience,
                request: stamp.request,
                kind,
                sequence,
                previous,
                event: event_id,
                issued,
                expires: issued
                    .checked_add(group::DELIVERY_TTL)
                    .context("Channel publication deadline")?,
            },
            group::MAX_APPLICATION,
        )?;
        let packet = self.group_packet(
            stamp.group,
            stamp.head,
            [0; 32],
            Payload::ChannelPublication {
                header: header.clone(),
                ciphertext: group::Limited::new(ciphertext)?,
            },
        )?;
        let position = PublicationHeader::position(&header, group::frame_id(&packet)?)?;
        change.apply.request = Some(RequestReceipt {
            id: stamp.request,
            intent,
            event: event_id,
        });
        store_event(
            change,
            event_id,
            event,
            Some(sequence),
            group::Limited::new(
                recipients
                    .iter()
                    .map(|peer| (*peer, Delivery::Queued))
                    .collect(),
            )?,
        )?;
        epoch.positions.push(position)?;
        change.channel.epochs.push(epoch.clone())?;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        change.queue(packet, recipients, Some(event_id), false)?;
        Ok(event_id)
    }

    fn continuing_channel_reader(
        &self,
        record: &Record,
        leaf: &Signed<group::Leaf>,
        mut head: Head,
    ) -> Result<bool> {
        if !record.roster.contains(leaf) || head.epoch > record.head.epoch {
            return Ok(false);
        }
        for _ in 0..=group::HEAD_ANCESTOR_LIMIT {
            if head == record.head {
                return Ok(true);
            }
            match self.group_child(record, head)? {
                Some(group::Decision::Commit(commit))
                    if commit.data.previous_roster.contains(leaf)
                        && commit.data.roster.contains(leaf) =>
                {
                    head = commit.data.head;
                }
                Some(group::Decision::Close(close)) if close.data.roster.contains(leaf) => {
                    head = group::closed_head(&close)?;
                }
                _ => return Ok(false),
            }
        }
        Ok(false)
    }

    pub(super) fn receive_channel_cursor(
        &mut self,
        record: Record,
        from: Peer,
        cursor: channel::Cursor,
    ) -> Result<()> {
        cursor.check()?;
        ensure!(
            record.genesis.data.creator == self.group_self_for(&record)?
                && matches!(record.phase, Phase::Active | Phase::Closed),
            "Only the publisher accepts a channel cursor"
        );
        let reader = record
            .roster
            .iter()
            .find(|leaf| leaf.data.peer == from && leaf.data.id == cursor.reader_leaf)
            .context("Unknown channel reader incarnation")?;
        let mut state = self.channel_state(&record)?;
        let old = state
            .cursors
            .iter()
            .find(|old| old.reader_leaf == reader.data.id)
            .copied();
        if old.is_some_and(|old| {
                old.head.epoch > cursor.head.epoch
                    || old.head == cursor.head
                        && (old.sequence > cursor.sequence
                            || old.sequence == cursor.sequence
                                && old.prefix.is_some()
                                && cursor.prefix.is_none())
            }) {
            return Ok(());
        }
        let mut windows = self.repository.channel_windows(record.id())?;
        if let Some((earliest, _, _)) = record.transitions.first()
            && cursor.head.epoch < earliest.epoch
        {
            let window = channel::WindowExhausted {
                reader_leaf: cursor.reader_leaf,
                requested: cursor.head,
                earliest: *earliest,
            };
            window.check()?;
            if windows.iter().any(|known| known.reader_leaf == cursor.reader_leaf
                && (known.requested == cursor.head || known.requested.epoch > cursor.head.epoch))
            {
                return Ok(());
            }
            windows.retain(|known| known.reader_leaf != cursor.reader_leaf);
            windows.push(window)?;
            let mut change = Change::edit(record)?;
            change.channel.windows = Some(windows);
            return self.save_group(change);
        }
        if !self.continuing_channel_reader(&record, reader, cursor.head)? {
            return Ok(());
        }
        if old == Some(cursor) && !windows.iter().any(|window| window.reader_leaf == cursor.reader_leaf) {
            return Ok(());
        }
        let epoch = self.repository.channel_epoch(record.id(), cursor.head)?;
        ensure!(
            cursor.sequence as usize <= epoch.positions.len()
                && (cursor.sequence == 0
                    || epoch.positions[cursor.sequence as usize - 1].event
                        == cursor.event.unwrap_or_default())
                && cursor.prefix.is_none_or(|id| epoch
                    .prefix
                    .as_ref()
                    .is_some_and(|prefix| prefix.data.decision == id)),
            "Channel cursor revision or position"
        );
        state
            .cursors
            .retain(|old| old.reader_leaf != cursor.reader_leaf);
        state.cursors.push(cursor)?;
        let mut change = Change::edit(record)?;
        let count = windows.len();
        windows.retain(|window| window.reader_leaf != cursor.reader_leaf);
        if windows.len() != count {
            change.channel.windows = Some(windows);
        }
        let earlier: Vec<_> = change
            .apply
            .record
            .debts
            .iter()
            .filter(|debt| {
                debt.target == from && debt.membership && debt.head.epoch < cursor.head.epoch
            })
            .copied()
            .collect();
        for debt in earlier {
            let packet = self
                .repository
                .group_packet(change.apply.record.id(), debt.wire_id)?;
            if matches!(
                packet.data.payload,
                Payload::Advance(_) | Payload::Closed(_)
            ) {
                self.finish_group_delivery(&mut change, debt, Delivery::Stored)?;
            }
        }
        change.channel.state = Some(state);
        self.save_group(change)
    }

    pub(super) fn note_channel_retirement(&self, change: &mut Change, earliest: Head) -> Result<()> {
        let record = &change.apply.record;
        if !record.local.as_ref().is_some_and(|leaf| leaf.data.peer == record.genesis.data.creator) {
            return Ok(());
        }
        let state = match &change.channel.state {
            Some(state) => state.clone(),
            None => self.channel_state(record)?,
        };
        let mut windows = match change.channel.windows.take() {
            Some(windows) => windows,
            None => self.repository.channel_windows(record.id())?,
        };
        for cursor in state.cursors.iter().filter(|cursor| cursor.head.epoch < earliest.epoch) {
            if !windows.iter().any(|window| window.reader_leaf == cursor.reader_leaf) {
                windows.push(channel::WindowExhausted {
                    reader_leaf: cursor.reader_leaf,
                    requested: cursor.head,
                    earliest,
                })?;
            }
        }
        change.channel.windows = Some(windows);
        Ok(())
    }

    pub(super) fn receive_channel_window(
        &mut self,
        record: Record,
        window: channel::WindowExhausted,
    ) -> Result<()> {
        window.check()?;
        let Some(local) = &record.local else { return Ok(()); };
        if record.phase != Phase::Active
            || local.data.peer == record.genesis.data.creator
            || record.head != window.requested
            || local.data.id != window.reader_leaf
        {
            return Ok(());
        }
        if self.repository.channel_windows(record.id())?.iter().any(|old| *old == window) {
            return Ok(());
        }
        let mut change = Change::edit(record)?;
        let mut windows = store::ChannelWindows::default();
        windows.push(window)?;
        change.channel.windows = Some(windows);
        self.save_group(change)
    }

    pub(super) fn channel_outgoing_for(
        &mut self,
        record: &Record,
        target: Peer,
        wall: u64,
        reaction_context: Option<u8>,
    ) -> Result<Option<Packet>> {
        let id = record.id();
        let own = self.group_self_for(record)?;
        let publisher = record.genesis.data.creator;
        if own != publisher {
            if target != publisher {
                return Ok(None);
            }
            let turn = reaction_context.map_or(0, |context| self.group_cursor[context_index(context)]);
            if turn % 4 == 1
                && self.repository.reactions_layout()?.upgrade.is_some()
                && let (_, Some(previous)) = self.repository.channel_reaction_pending(id)?
            {
                let tag = self.repository.revision_roster(id, record.head)?;
                if tag.as_ref().is_some_and(|tag| db::reactions::room_domain(record, tag).ok() == Some(previous.domain)) {
                    return Ok(Some(self.group_packet(id, previous.head, target.device, Payload::ChannelReactionStatus {
                        event: previous.event, wire_id: previous.wire_id, request: previous.request,
                    })?));
                }
            }
            if let Some(debt) = record.debts.iter().find(|debt| debt.target == target) {
                let packet = self.repository.group_packet(id, debt.wire_id)?;
                if !matches!(packet.data.payload, Payload::ChannelReaction { .. }) {
                    return Ok(Some(packet));
                }
                if let Some(context) = reaction_context && turn % 4 != 0
                    && self.room_reaction_route(context, &packet.data.payload)?
                    && self.reaction_retry_allowed(context, id, debt, wall)
                {
                    return Ok(Some(packet));
                }
            }
            if record.phase != Phase::Active
                && !(record.phase == Phase::Closed && record.closure.is_some())
            {
                return Ok(None);
            }
            let leaf = record.local.as_ref().context("Missing channel reader")?;
            if self.repository.channel_windows(id)?.iter().any(|window| {
                window.reader_leaf == leaf.data.id && window.requested == record.head
            }) {
                return Ok(None);
            }
            let epoch = self.repository.channel_epoch(id, record.head)?;
            let cursor = channel::Cursor {
                reader_leaf: leaf.data.id,
                head: record.head,
                sequence: epoch.positions.len() as u32,
                event: epoch.positions.last().map(|position| position.event),
                prefix: epoch.prefix.as_ref().map(|prefix| prefix.data.decision),
            };
            return Ok(Some(self.group_packet(
                id,
                record.head,
                publisher.device,
                Payload::ChannelCursor(cursor),
            )?));
        }
        for debt in record
            .debts
            .iter()
            .filter(|debt| debt.target == target && debt.membership)
        {
            let packet = self.repository.group_packet(id, debt.wire_id)?;
            if matches!(
                packet.data.payload,
                Payload::Invite(_) | Payload::Welcome { .. } | Payload::Removed { .. }
            ) {
                return Ok(Some(packet));
            }
        }
        let Some(leaf) = record.roster.iter().find(|leaf| leaf.data.peer == target) else {
            return Ok(None);
        };
        if let Some(window) = self.repository.channel_windows(id)?.iter()
            .find(|window| window.reader_leaf == leaf.data.id)
        {
            return Ok(Some(self.group_packet(
                id,
                window.requested,
                target.device,
                Payload::ChannelWindowExhausted(*window),
            )?));
        }
        let state = self.channel_state(record)?;
        let Some(cursor) = state
            .cursors
            .iter()
            .find(|cursor| cursor.reader_leaf == leaf.data.id)
        else {
            return Ok(None);
        };
        if !self.continuing_channel_reader(record, leaf, cursor.head)? {
            return Ok(None);
        }
        let epoch = self.repository.channel_epoch(id, cursor.head)?;
        if let Some(prefix) = &epoch.prefix
            && cursor.prefix != Some(prefix.data.decision)
        {
            return Ok(Some(self.group_packet(
                id,
                cursor.head,
                target.device,
                Payload::ChannelPrefix(prefix.clone()),
            )?));
        }
        // A cursor locates delivery. Only the exact receipt settles the
        // corresponding debt, including when the preceding reply was lost.
        if let Some(debt) = record.debts.iter().find(|debt| {
            debt.target == target
                && debt.head == cursor.head
                && epoch
                    .positions
                    .iter()
                    .take(cursor.sequence as usize)
                    .any(|position| position.wire == debt.wire_id)
        }) {
            return Ok(Some(self.channel_debt_packet(record, *debt)?));
        }
        if let Some(position) = epoch.positions.get(cursor.sequence as usize) {
            if wall >= position.expires {
                let skip = Signed::new(
                    &self.group_signer(id)?,
                    channel::POSITION,
                    channel::Skip {
                        channel: id,
                        parent: cursor.head,
                        position: *position,
                    },
                    channel::PREFIX_LIMIT,
                )?;
                return Ok(Some(self.group_packet(
                    id,
                    cursor.head,
                    target.device,
                    Payload::ChannelSkip(skip),
                )?));
            }
            if let Some(debt) = record
                .debts
                .iter()
                .find(|debt| debt.wire_id == position.wire && debt.target == target)
            {
                return Ok(Some(self.channel_debt_packet(record, *debt)?));
            }
            return Ok(None);
        }
        if let Some(decision) = self.group_child(record, cursor.head)? {
            let (recipient, payload) = match decision {
                group::Decision::Commit(transition) => ([0; 32], Payload::Advance(transition)),
                group::Decision::Close(closure) => (target.device, Payload::Closed(closure)),
            };
            return Ok(Some(self.group_packet(
                id,
                cursor.head,
                recipient,
                payload,
            )?));
        }
        Ok(None)
    }

    fn channel_debt_packet(&mut self, record: &Record, debt: Debt) -> Result<Packet> {
        let packet = self.repository.group_packet(record.id(), debt.wire_id)?;
        if let Some(event) = debt.event
            && let Some(mut history) = self.repository.group_event(record.id(), event)?
            && let Some((_, state)) = history
                .deliveries
                .iter_mut()
                .find(|(peer, _)| *peer == debt.target)
            && *state == Delivery::Queued
        {
            *state = Delivery::Unknown;
            let mut change = Change::edit(record.clone())?;
            change.apply.history.push(history);
            self.save_group(change)?;
        }
        Ok(packet)
    }

    pub(super) fn receive_channel_prefix(
        &self,
        change: &mut Change,
        prefix: Signed<channel::EpochPrefix>,
    ) -> Result<()> {
        let record = &change.apply.record;
        prefix.verify(
            record.genesis.data.creator.device,
            channel::PREFIX,
            channel::PREFIX_LIMIT,
        )?;
        prefix
            .data
            .check(record.id(), record.head, prefix.data.decision)?;
        let mut epoch = self.repository.channel_epoch(record.id(), record.head)?;
        ensure!(
            prefix.data.positions.starts_with(&epoch.positions)
                && epoch.prefix.as_ref().is_none_or(|known| known == &prefix),
            "Channel prefix conflicts with durable replay"
        );
        epoch.prefix = Some(prefix);
        change.channel.epochs.push(epoch)?;
        Ok(())
    }

    pub(super) fn receive_channel_skip(
        &mut self,
        change: &mut Change,
        skip: Signed<channel::Skip>,
    ) -> Result<()> {
        let record = &mut change.apply.record;
        skip.verify(
            record.genesis.data.creator.device,
            channel::POSITION,
            channel::PREFIX_LIMIT,
        )?;
        let position = skip.data.position;
        let wall = now()?;
        let recorded = self.repository.account_profile()?.wall_high_water;
        ensure!(
            record.phase == Phase::Active
                && record.id() == skip.data.channel
                && record.head == skip.data.parent
                && wall >= position.expires
                && wall >= self.group_clock_floor(recorded),
            "Channel deadline or scope"
        );
        let mut epoch = self.repository.channel_epoch(record.id(), record.head)?;
        check_next(&epoch, &position)?;
        epoch.positions.push(position)?;
        epoch.skipped.push(position.sequence)?;
        let publisher = record
            .roster
            .iter()
            .find(|member| member.data.peer == record.genesis.data.creator)
            .context("Missing channel publisher")?;
        let frontier = Frontier {
            member: publisher.data.id,
            sequence: position.sequence,
            event: position.event,
        };
        record.frontier = group::Limited::new(vec![frontier])?;
        let mut state = self.channel_state(record)?;
        state.skipped = state
            .skipped
            .checked_add(1)
            .context("Channel skip counter")?;
        change.channel.state = Some(state);
        change.channel.epochs.push(epoch)?;
        Ok(())
    }

    pub(super) fn channel_publication_receipt(
        &self,
        record: &Record,
        header: &Signed<PublicationHeader>,
        wire_id: Id,
    ) -> Result<Option<Delivery>> {
        let epoch = self
            .repository
            .channel_epoch(record.id(), header.data.head)?;
        let position = PublicationHeader::position(header, wire_id)?;
        Ok(epoch
            .positions
            .get(position.sequence.saturating_sub(1) as usize)
            .filter(|known| **known == position)
            .map(|_| {
                if epoch.skipped.contains(&position.sequence) {
                    Delivery::Expired
                } else {
                    Delivery::Stored
                }
            }))
    }

    pub(super) fn receive_channel_publication(
        &mut self,
        change: &mut Change,
        header: Signed<PublicationHeader>,
        wire_id: Id,
        ciphertext: &[u8],
    ) -> Result<Id> {
        let record = &change.apply.record;
        let body = &header.data;
        let id = record.id();
        let wall = now()?;
        let publisher = record
            .roster
            .iter()
            .find(|member| member.data.peer == record.genesis.data.creator)
            .context("Missing channel publisher")?;
        header.verify(
            publisher.data.peer.device,
            channel::HEADER,
            group::MAX_APPLICATION,
        )?;
        body.check()?;
        ensure!(
            record.phase == Phase::Active
                && body.channel == id
                && body.head == record.head
                && body.publisher_leaf == publisher.data.id
                && body.audience == self.channel_audience(record)?
                && wall < body.expires
                && body.issued <= wall.saturating_add(5 * 60),
            "Channel publication audience, origin or deadline"
        );
        let mut epoch = self.repository.channel_epoch(id, body.head)?;
        let position = PublicationHeader::position(&header, wire_id)?;
        check_next(&epoch, &position)?;
        let work = self.group_protect(id)?;
        let event = match body.kind {
            PublicationKind::Text => {
                let event =
                    work.decrypt_in(publisher, body.head, ciphertext, channel::PUBLICATION)?;
                ensure!(
                    !event.data.text.trim().is_empty() && event.data.text.len() <= group::MAX_TEXT,
                    "Channel publication text limit"
                );
                Application::Text(event)
            }
            PublicationKind::File => {
                let (scope, audience) = GroupFileScope::from_channel(
                    body.audience.revision,
                    publisher,
                    &record.roster,
                )?;
                let local = record.local.as_ref().context("Missing channel reader")?;
                ensure!(
                    audience.contains(&file::LeafIdentity::from_leaf(local)?),
                    "Channel file original audience"
                );
                let (event, descriptor) =
                    work.decrypt_channel_file(publisher, body.head, scope, ciphertext)?;
                change.file = Some(FileChange::Receive {
                    event: body.event,
                    file: FileRecord::new(audience, &descriptor)?,
                });
                Application::File(event)
            }
            PublicationKind::Revision => {
                Application::Revision(work.decrypt_revision(publisher, body.head, ciphertext, true, false)?)
            }
            PublicationKind::Reply => {
                Application::Reply(work.decrypt_reply(publisher, body.head, ciphertext, true)?)
            }
            PublicationKind::ReplyRevision => {
                Application::ReplyRevision(work.decrypt_revision(publisher, body.head, ciphertext, true, true)?)
            }
        };
        let opened = event.header();
        ensure!(
            event.id()? == body.event
                && opened.request == body.request
                && opened.sequence == body.sequence
                && opened.previous == body.previous
                && opened.parents.is_empty(),
            "Channel header does not match the MLS content"
        );
        store_event(
            change,
            body.event,
            event,
            Some(body.sequence),
            Default::default(),
        )?;
        epoch.positions.push(position)?;
        change.channel.epochs.push(epoch)?;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        Ok(body.event)
    }
}

pub(super) fn channel_file_intent_matches(intent: &PublicationIntent, file: Intent) -> bool {
    intent.channel == file.group
        && intent.request == file.request
        && file.head.epoch == u64::MAX
        && intent.audience.revision == file.head.id
        && matches!(intent.content, ContentIntent::File { object, revision, .. }
            if object == file.object && revision == file.revision)
}

fn next_position(epoch: &ChannelEpoch) -> Result<(u32, Option<Id>)> {
    ensure!(
        epoch.positions.len() < channel::EPOCH_PUBLICATIONS,
        "Channel sequence cap"
    );
    Ok((
        epoch.positions.len() as u32 + 1,
        epoch.positions.last().map(|position| position.event),
    ))
}
