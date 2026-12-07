use super::*;
use db::group_attachments::{Change as FileChange, Copy, FileRecord, Intent, State};
use kilogram_protocol::group_files_v1::{
    self as file, Audience, GroupFileDescriptor, GroupFileScope,
};

impl Owner2 {
    pub(super) fn group_file_context(&mut self, record: &Record, peer: Peer) -> Result<u8> {
        let context = self.room_context_for(record, peer)?;
        let (snapshot, current) = self.require(context, false)?;
        ensure!(
            Kind::genesis_mode(&record.genesis)?.1
                || super::peer(&current.peers[usize::from(1 - snapshot.head.role)]) == peer,
            "Участник изменил устройство или разрешение"
        );
        ensure!(
            self.leases[context_index(context)]
                .as_ref()
                .is_none_or(|lease| {
                    !lease.valid.load(std::sync::atomic::Ordering::Acquire)
                        || std::time::Instant::now() >= lease.deadline
                        || super::super::group_transfer::supports_group_files(&lease.connection)
                }),
            "Текущая связь не поддерживает файлы в группах"
        );
        self.current_group_feature(&snapshot, &current)?;
        Ok(context)
    }

    pub(in crate::ordered_dialog::runtime2) fn group_file_scope(
        &mut self,
        id: Id,
        head: Head,
    ) -> Result<(GroupFileScope, Audience)> {
        ensure!(
            self.repository.group_files_ready(),
            "Групповые файлы недоступны"
        );
        self.file_io()?;
        let record = self.group_record_exact(id, head)?;
        ensure!(
            record.phase == Phase::Active,
            "Группа недоступна для файлов"
        );
        let identity = self.group_self_for(&record)?;
        let own = record
            .local
            .as_ref()
            .filter(|leaf| leaf.data.peer == identity && record.roster.contains(leaf))
            .context("Устройство не состоит в группе")?;
        let (scope, audience) = match record.kind()? {
            Kind::Group => GroupFileScope::from_roster(head, own, &record.roster)?,
            Kind::Channel => {
                ensure!(record.genesis.data.creator == identity, "Публиковать может только издатель");
                GroupFileScope::from_channel(self.channel_audience(&record)?.revision, own, &record.roster)?
            }
        };
        for recipient in audience.iter() {
            self.group_file_context(&record, recipient.peer)?;
        }
        Ok((scope, audience))
    }

    pub(in crate::ordered_dialog::runtime2) fn change_group_file(
        &mut self,
        change: FileChange,
    ) -> Result<()> {
        let generation = self.repository.generation();
        let result = self.repository.account_commit(
            generation,
            shared_admin::random()?,
            db::AccountOperation::GroupFile(change),
            &mut || Ok(()),
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
        }
        result?;
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn group_copy(
        &self,
        group: Id,
        object: Id,
    ) -> Result<Copy> {
        self.repository
            .group_file_copies()?
            .into_iter()
            .find(|copy| copy.scope.group == group && copy.object == object)
            .context("Локальная копия недоступна")
    }

    pub(in crate::ordered_dialog::runtime2) fn group_file_request(
        &self,
        intent: Intent,
    ) -> Result<Option<Id>> {
        if let Some(receipt) = self
            .repository
            .group_request(intent.group, intent.request)?
        {
            let row = self
                .repository
                .group_event(intent.group, receipt.event)?
                .context("Сохранённое файловое сообщение недоступно")?;
            let Application::File(event) = row.event else {
                anyhow::bail!("Идентификатор отправки уже связан с другим сообщением");
            };
            if let Some(original) = self.repository.channel_original_intent(intent.group, intent.request)? {
                ensure!(channels::channel_file_intent_matches(&original, intent)
                    && original.digest()? == receipt.intent
                    && matches!(original.content, channel::ContentIntent::File { descriptor_digest, .. }
                        if descriptor_digest == event.data.descriptor),
                    "Идентификатор публикации уже связан с другим файлом");
            } else {
                ensure!(receipt.intent == intent.digest()?, "Идентификатор отправки уже связан с другим сообщением");
            }
            return Ok(Some(receipt.event));
        }
        if let Some(state) = self.repository.channel_state(intent.group)?
            && let Some(original) = state.intents.iter().find(|original| original.request == intent.request)
        {
            ensure!(channels::channel_file_intent_matches(original, intent),
                "Идентификатор публикации уже используется");
        }
        if let Some(pending) = self.repository.group_file_intent(intent.object)? {
            ensure!(
                pending == intent,
                "Другое намерение уже использует эту копию"
            );
        }
        Ok(None)
    }

    pub(in crate::ordered_dialog::runtime2) fn send_group_file(
        &mut self,
        intent: Intent,
    ) -> Result<Id> {
        self.plan_room_file(intent, None)
    }

    pub(super) fn plan_room_file(&mut self, intent: Intent, forward: Option<(u64, u64)>) -> Result<Id> {
        if let Some(event) = self.group_file_request(intent)? {
            ensure!(forward.is_none(), "Forward request already claimed");
            return Ok(event);
        }
        let record = self.repository.group_record(intent.group)?.context("Группа недоступна")?;
        if record.kind()? == Kind::Channel {
            return self.publish_channel_file(record, intent, forward);
        }
        let (scope, audience) = self.group_file_scope(intent.group, intent.head)?;
        ensure!(record.head == intent.head, "Состав группы изменился");
        let copy = self.group_copy(intent.group, intent.object)?;
        ensure!(
            copy.scope == scope && copy.state == State::Ready && copy.revision == intent.revision,
            "Состав группы или подготовленная копия изменились"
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
        let file = self
            .repository
            .group_file_draft(copy.object)?
            .context("Подготовленная копия недоступна")?;
        ensure!(file.audience == audience, "Состав группы изменился");
        let descriptor = file.descriptor()?;
        let own = record
            .local
            .as_ref()
            .context("Устройство не состоит в группе")?;
        let previous = record.frontier.iter().find(|row| row.member == own.data.id);
        let sequence = previous
            .map_or(0, |row| row.sequence)
            .checked_add(1)
            .context("Group sequence exhausted")?;
        let event = file::FileEvent {
            scope,
            request: intent.request,
            sequence,
            previous: previous.map(|row| row.event),
            parents: group::Limited::new(
                record
                    .frontier
                    .iter()
                    .filter(|row| row.member != own.data.id)
                    .map(|row| row.event)
                    .collect(),
            )?,
            descriptor: descriptor.digest()?,
        }
        .sign(&self.group_signer(intent.group)?)?;
        let id = file::event_id(&event)?;
        let publication_gate = if forward.is_some() {
            let roster: Vec<_> = record.roster.iter().map(|leaf| leaf.data.peer).collect();
            Some(self.room_audience(&record, &roster, None)?)
        } else {
            None
        };
        if forward.is_none() && self.repository.group_file_intent(copy.object)?.is_none() {
            self.change_group_file(FileChange::Remember(intent))?;
        }
        let work = self.group_protect(intent.group)?;
        let ciphertext = group::Limited::new(work.encrypt_file(own, &event, &descriptor)?)?;
        let packet = self.group_packet(
            intent.group,
            intent.head,
            [0; 32],
            Payload::File {
                event: id,
                ciphertext,
            },
        )?;
        let event = Application::File(event);
        let height = self
            .group_event_height(intent.group, event.header())?
            .context("Исходная история группы неполна")?;
        let peers: Vec<_> = audience.iter().map(|leaf| leaf.peer).collect();
        let mut next = Change::edit(record)?;
        next.publication_gate = publication_gate;
        store_event(
            &mut next,
            id,
            event,
            Some(height),
            group::Limited::new(peers.iter().map(|peer| (*peer, Delivery::Queued)).collect())?,
        )?;
        next.apply.request = Some(RequestReceipt {
            id: intent.request,
            intent: intent.digest()?,
            event: id,
        });
        next.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        next.queue(packet, &peers, Some(id), false)?;
        next.file = Some(FileChange::Publish { intent, event: id });
        self.save_group_publication(next, forward.map(|(revision, expires)| {
            (revision, expires, Some(db::forwarding::RoomIntent::Group(intent)))
        }))?;
        Ok(id)
    }

    pub(in crate::ordered_dialog::runtime2) fn cancel_group_file_intent(
        &mut self,
        intent: Intent,
    ) -> Result<()> {
        ensure!(
            self.group_file_request(intent)?.is_none(),
            "Исходный файл уже поставлен в очередь"
        );
        if let Some(record) = self.repository.group_record(intent.group)?
            && record.kind()? == Kind::Channel
        {
            return self.cancel_channel_file(&record, intent);
        }
        self.change_group_file(FileChange::CancelIntent(intent))
    }

    pub(super) fn receive_group_file(
        &mut self,
        next: &mut Change,
        from: Peer,
        head: Head,
        event: Id,
        ciphertext: &[u8],
    ) -> Result<Delivery> {
        let record = &next.apply.record;
        ensure!(
            record.phase == Phase::Active,
            "Group file received after local leave"
        );
        let sender = record
            .roster
            .iter()
            .find(|leaf| leaf.data.peer == from)
            .context("Group file author is not a member")?;
        if head != record.head {
            ensure!(
                head.epoch < record.head.epoch,
                "Group epoch catch-up required"
            );
            return Ok(Delivery::EpochChanged);
        }
        let local = record.local.as_ref().context("Local group file member")?;
        let (scope, audience) = GroupFileScope::from_roster(head, sender, &record.roster)?;
        ensure!(
            audience.contains(&file::LeafIdentity::from_leaf(local)?),
            "Group file audience"
        );
        if let Some(row) = self.repository.group_event(record.id(), event)? {
            ensure!(
                matches!(&row.event, Application::File(existing) if existing.data.scope == scope),
                "Group file event type/author"
            );
            return Ok(if row.waiting {
                Delivery::AwaitingParent
            } else {
                Delivery::Stored
            });
        }
        let work = self.group_protect(record.id())?;
        let (signed, descriptor, authenticated_audience) =
            work.decrypt_file(sender, head, &record.roster, ciphertext)?;
        ensure!(
            audience == authenticated_audience,
            "Group file audience changed"
        );
        ensure!(file::event_id(&signed)? == event, "Group file event ID");
        let incoming = Application::File(signed);
        self.check_group_application_sequence(record, incoming.header())?;
        let height = self.group_event_height(record.id(), incoming.header())?;
        let file = FileRecord::new(audience, &descriptor)?;
        store_event(next, event, incoming, height, Default::default())?;
        next.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        next.file = Some(FileChange::Receive { event, file });
        Ok(if height.is_some() {
            Delivery::Stored
        } else {
            Delivery::AwaitingParent
        })
    }

    pub(in crate::ordered_dialog::runtime2) fn group_file_descriptor(
        &self,
        group: Id,
        event: Id,
    ) -> Result<(FileRecord, GroupFileDescriptor)> {
        let file = self
            .repository
            .group_file(group, event)?
            .context("Описание файла недоступно")?;
        let descriptor = file.descriptor()?;
        Ok((file, descriptor))
    }

    pub(in crate::ordered_dialog::runtime2) fn download_group_file(
        &mut self,
        group: Id,
        head: Head,
        event: Id,
        revision: Option<u64>,
        paused: bool,
    ) -> Result<()> {
        let record = self.group_record_exact(group, head)?;
        let copy = self
            .repository
            .group_file_copies()?
            .into_iter()
            .find(|copy| copy.scope.group == group && copy.state.event() == Some(event));
        if paused {
            let copy = copy.context("Скачивание не начато")?;
            ensure!(revision == Some(copy.revision), "Копия изменилась");
            return self.change_group_file(FileChange::Pause {
                object: copy.object,
                revision: copy.revision,
                paused,
            });
        }
        let (file, descriptor) = self.group_file_descriptor(group, event)?;
        ensure!(
            record.phase == Phase::Active,
            "Состав группы больше не разрешает скачивание"
        );
        let own = record
            .local
            .as_ref()
            .context("Устройство не состоит в группе")?;
        ensure!(
            record.roster.contains(own)
                && file.audience.contains(&file::LeafIdentity::from_leaf(own)?),
            "Файл отправлен другому составу группы"
        );
        let mut author_present = false;
        for author in record
            .roster
            .iter()
            .filter(|leaf| leaf.data.id == descriptor.scope.author.member)
        {
            author_present = file::LeafIdentity::from_leaf(author)? == descriptor.scope.author;
        }
        ensure!(author_present, "Исходный автор больше не состоит в группе");
        self.group_file_context(&record, descriptor.scope.author.peer)?;
        self.file_io()?;
        if let Some(copy) = copy {
            ensure!(revision == Some(copy.revision), "Копия изменилась");
            self.change_group_file(FileChange::Pause {
                object: copy.object,
                revision: copy.revision,
                paused,
            })
        } else {
            ensure!(revision.is_none(), "Копия изменилась");
            self.change_group_file(FileChange::Download {
                group,
                event,
                object: shared_admin::random()?,
            })
        }
    }
}
