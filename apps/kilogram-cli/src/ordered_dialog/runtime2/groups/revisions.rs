use super::*;
use db::revisions::{Chain, Location, RosterTag};
use kilogram_protocol::{group_files_v1::LeafIdentity, revisions_v1 as rev};
use serde_json::{Value, json};

fn revision_source(application: &Application, reply: bool) -> Result<&Signed<rev::Event>> {
    match (application, reply) {
        (Application::Revision(signed), false) | (Application::ReplyRevision(signed), true) => Ok(signed),
        _ => anyhow::bail!("Incorrect revision history kind"),
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn group_revision_audit(
        &self,
        id: Id,
        event: Id,
    ) -> Result<Value> {
        let record = self
            .repository
            .group_record(id)?
            .context("Переписка недоступна")?;
        ensure!(record.phase != Phase::Retiring, "Идёт удаление архива");
        let Some(row) = self.repository.group_event(id, event)? else {
            return Ok(Value::Null);
        };
        let reply = matches!(row.event, Application::ReplyRevision(_));
        let signed = revision_source(&row.event, reply)?;
        ensure!(signed.data.group == id && rev::Event::id(signed)? == event, "Источник версии изменился");
        if let Some(original) = self.repository.group_event(id, signed.data.revision.original.event)? {
            ensure!(original.event.text().is_some()
                && matches!(original.event, Application::Reply(_)) == reply, "Incorrect revision history kind");
        }
        Ok(
            json!({"event":hex(&event),"source":signed,"reply_revision":reply,"waiting_for_history":row.waiting,
            "dependency_unavailable":self.repository.revision_is_unavailable(Location::Group(id),event)?}),
        )
    }

    pub(in crate::ordered_dialog::runtime2) fn cancel_group_revision(
        &mut self,
        id: Id,
        revision: &rev::Revision,
    ) -> Result<()> {
        revision.check()?;
        ensure!(
            self.group_revision_request(id, revision)?.is_none(),
            "Исходная редакция уже сохранена"
        );
        let record = self
            .repository
            .group_record(id)?
            .context("Переписка недоступна")?;
        if record.kind()? != Kind::Channel {
            return Ok(());
        }
        self.cancel_channel_revision(&record, revision)
    }

    pub(in crate::ordered_dialog::runtime2) fn group_revision_request(
        &self,
        id: Id,
        revision: &rev::Revision,
    ) -> Result<Option<Id>> {
        ensure!(revision.original.scope.id() == id, "Revision request scope");
        let Some(receipt) = self.repository.group_request(id, revision.request)? else {
            return Ok(None);
        };
        let row = self
            .repository
            .group_event(id, receipt.event)?
            .context("Missing revision original")?;
        ensure!(
            matches!(row.event, Application::Revision(ref event) | Application::ReplyRevision(ref event)
                if &event.data.revision == revision),
            "Идентификатор редакции уже связан с другим запросом"
        );
        Ok(Some(receipt.event))
    }

    fn group_revision_subject(
        &self,
        record: &Record,
        event: Id,
    ) -> Result<(rev::Original, RosterTag)> {
        let row = self
            .repository
            .group_event(record.id(), event)?
            .context("Исходное сообщение недоступно")?;
        ensure!(!row.waiting, "Исходное сообщение ещё ожидает историю");
        ensure!(row.event.text().is_some(), "Редактировать и отзывать можно только исходные текстовые сообщения");
        let text = row.event.header();
        let tag = self
            .repository
            .revision_roster(record.id(), text.head)?
            .context("Не удалось подтвердить исходный состав")?;
        let leaf = tag
            .members
            .iter()
            .find(|leaf| leaf.member == text.member && leaf.peer.device == text.author)
            .copied()
            .context("Не удалось подтвердить исходный лист автора")?;
        let scope = match record.kind()? {
            Kind::Group => rev::Scope::Group {
                id: record.id(),
                head: text.head,
            },
            Kind::Channel => rev::Scope::Channel {
                id: record.id(),
                head: text.head,
            },
        };
        Ok((
            rev::Original {
                scope,
                event,
                author: rev::Author::Member(leaf),
                audience: Some(tag.audience),
            },
            tag,
        ))
    }

    fn author_revision_gate(&mut self, record: &Record) -> Result<PublicationGate> {
        ensure!(
            self.repository.revisions_layout()?.upgrade.is_some(),
            "Редакции недоступны на этом профиле"
        );
        let roster = record
            .roster
            .iter()
            .map(|leaf| leaf.data.peer)
            .collect::<Vec<_>>();
        let publisher = (record.kind()? == Kind::Channel).then_some(record.genesis.data.creator);
        let gate = self.room_audience(record, &roster, publisher)?;
        self.require_room_revision_audience(record, &roster)?;
        Ok(gate)
    }

    pub(super) fn require_revision_audience(&mut self, roster: &[Peer]) -> Result<()> {
        let own = self.group_self()?;
        let directory = self.repository.account_profile()?.directory;
        for peer in roster.iter().filter(|peer| **peer != own) {
            let (index, _) = directory
                .relationships
                .iter()
                .enumerate()
                .find(|(_, relation)| {
                    relation
                        .peer
                        .as_ref()
                        .is_some_and(|pin| pin.account == peer.account)
                })
                .context("Нет личного разрешения участника")?;
            let (snapshot, current) = self.require((index * 2) as u8, false)?;
            self.current_revision_support(&snapshot, &current)?;
        }
        Ok(())
    }

    pub(super) fn require_channel_revision_audience(
        &mut self,
        record: &Record,
        roster: &[Peer],
    ) -> Result<()> {
        if record.kind()? == Kind::Channel
            && self
                .repository
                .revisions_required(Location::Group(record.id()), [0; 32])?
        {
            self.require_room_revision_audience(record, roster)?;
        }
        Ok(())
    }

    fn require_room_revision_audience(&mut self, record: &Record, roster: &[Peer]) -> Result<()> {
        if !Kind::genesis_mode(&record.genesis)?.1 { return self.require_revision_audience(roster); }
        let own = self.group_self_for(record)?;
        let kind = record.kind()?;
        let publisher = record.genesis.data.creator;
        for peer in roster.iter().filter(|peer| **peer != own) {
            if kind == Kind::Channel && own != publisher && *peer != publisher { continue; }
            let context = self.room_context_for(record, *peer)?;
            let (snapshot, current) = self.require(context, false)?;
            self.current_revision_support(&snapshot, &current)?;
        }
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn send_group_revision(
        &mut self,
        id: Id,
        captured: Head,
        revision: rev::Revision,
    ) -> Result<Id> {
        if let Some(event) = self.group_revision_request(id, &revision)? {
            return Ok(event);
        }
        revision.check()?;
        let record = self
            .repository
            .group_record(id)?
            .context("Переписка недоступна")?;
        ensure!(
            record.kind()? == Kind::Channel || record.head == captured,
            "Состав группы изменился"
        );
        ensure!(
            record.phase == Phase::Active && record.roster.len() >= 2,
            "Состав недоступен"
        );
        let local = record
            .local
            .as_ref()
            .context("Нет действующего листа автора")?
            .clone();
        let kind = record.kind()?;
        let (original, base) = self.group_revision_subject(&record, revision.original.event)?;
        let reply_revision = matches!(self.repository.group_event(id, original.event)?.map(|row| row.event),
            Some(Application::Reply(_)));
        if reply_revision {
            ensure!(!matches!(&revision.operation, rev::Operation::Edit(text) if text.len() > kilogram_protocol::replies_v1::MAX_TEXT),
                "Ответ слишком длинный");
        }
        let own = self.group_self_for(&record)?;
        ensure!(
            original == revision.original
                && original.author == rev::Author::Member(LeafIdentity::from_leaf(&local)?)
                && own == local.data.peer
                && (kind == Kind::Group || own == record.genesis.data.creator),
            "Редактировать можно только собственный текст"
        );
        let tag = self
            .repository
            .revision_roster(id, record.head)?
            .context("Текущий состав недоступен")?;
        let chain = match self
            .repository
            .revision_chain(Location::Group(id), original.event)?
        {
            Some(chain) => chain,
            None => Chain::new(original, Some(base))?,
        };
        ensure!(
            chain.may_extend(&revision, Some(&tag)),
            "Версия или аудитория сообщения изменилась"
        );
        let mut gate = self.author_revision_gate(&record)?;
        if reply_revision {
            let roster: Vec<_> = record.roster.iter().map(|leaf| leaf.data.peer).collect();
            self.reply_audience(&record, &roster, &mut gate)?;
        }
        if kind == Kind::Channel {
            return self.publish_channel_revision(record, &local, revision, tag.audience, reply_revision, gate);
        }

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
        let previous = record
            .frontier
            .iter()
            .find(|entry| entry.member == local.data.id);
        let sequence = previous
            .map_or(0, |entry| entry.sequence)
            .checked_add(1)
            .context("Последовательность группы исчерпана")?;
        let parents = group::Limited::new(
            record
                .frontier
                .iter()
                .filter(|entry| entry.member != local.data.id)
                .map(|entry| entry.event)
                .collect(),
        )?;
        let request = revision.request;
        let intent = revision.intent()?;
        let signed = Signed::new(
            &self.group_signer(id)?,
            if reply_revision { kilogram_protocol::replies_v1::GROUP_REVISION } else { rev::GROUP_EVENT },
            rev::Event {
                group: id,
                head: captured,
                member: local.data.id,
                sequence,
                previous: previous.map(|value| value.event),
                parents,
                revision,
            },
            group::MAX_APPLICATION,
        )?;
        let event = rev::Event::id(&signed)?;
        let work = self.group_protect(id)?;
        let ciphertext = group::Limited::new(work.encrypt_revision(&local, &signed)?)?;
        let packet = self.group_packet(
            id,
            captured,
            [0; 32],
            if reply_revision { Payload::ReplyRevision { event, ciphertext } } else { Payload::Revision { event, ciphertext } },
        )?;
        let targets: Vec<_> = record
            .roster
            .iter()
            .filter(|leaf| **leaf != local)
            .map(|leaf| leaf.data.peer)
            .collect();
        let mut next = Change::edit(record)?;
        next.publication_gate = Some(gate);
        let application = if reply_revision { Application::ReplyRevision(signed) } else { Application::Revision(signed) };
        let height = self
            .group_event_height(id, application.header())?
            .context("История группы неполна")?;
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
        next.apply.request = Some(RequestReceipt {
            id: request,
            intent,
            event,
        });
        next.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        next.queue(packet, &targets, Some(event), false)?;
        self.save_group(next)?;
        Ok(event)
    }

    pub(super) fn receive_group_revision(
        &self,
        change: &mut Change,
        from: Peer,
        head: Head,
        id: Id,
        ciphertext: &[u8],
        reply_revision: bool,
    ) -> Result<Delivery> {
        let record = &change.apply.record;
        ensure!(
            record.kind()? == Kind::Group && record.phase == Phase::Active,
            "Group revision membership"
        );
        let sender = record
            .roster
            .iter()
            .find(|leaf| leaf.data.peer == from)
            .context("Unknown revision author")?;
        if record.head != head {
            ensure!(
                head.epoch < record.head.epoch,
                "Group epoch catch-up required"
            );
            return Ok(Delivery::EpochChanged);
        }
        if let Some(existing) = self.repository.group_event(record.id(), id)? {
            ensure!(
                matches!(existing.event, Application::ReplyRevision(_)) == reply_revision
                    && matches!(existing.event, Application::Revision(ref event) | Application::ReplyRevision(ref event)
                    if event.author == from.device && event.data.head == head),
                "Revision ID/author"
            );
            return Ok(if existing.waiting {
                Delivery::AwaitingParent
            } else {
                Delivery::Stored
            });
        }
        let work = self.group_protect(record.id())?;
        let signed = work.decrypt_revision(sender, head, ciphertext, false, reply_revision)?;
        ensure!(rev::Event::id(&signed)? == id, "Group revision digest");
        let application = if reply_revision { Application::ReplyRevision(signed) } else { Application::Revision(signed) };
        self.check_group_application_sequence(record, application.header())?;
        let height = self.group_event_height(record.id(), application.header())?;
        store_event(change, id, application, height, Default::default())?;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        Ok(if height.is_some() {
            Delivery::Stored
        } else {
            Delivery::AwaitingParent
        })
    }

    pub(in crate::ordered_dialog::runtime2) fn group_version_projection(&self, record: &Record, event: Id, reply: bool) -> Result<Value> {
        let Some(chain) = self
            .repository
            .revision_chain(Location::Group(record.id()), event)?
        else {
            return Ok(Value::Null);
        };
        let tip = chain.tip();
        let text = if let Some(node) = tip {
            let row = self
                .repository
                .group_event(record.id(), node.event)?
                .context("Missing revision history")?;
            let signed = revision_source(&row.event, reply)?;
            let revision = &signed.data.revision;
            ensure!(!row.waiting && revision.original == chain.original
                && revision.predecessor == node.predecessor && revision.version == node.version
                && matches!(revision.operation, rev::Operation::Retract) == node.retracted,
                "Источник версии изменился");
            match &revision.operation {
                rev::Operation::Edit(text) => Some(text.to_owned()),
                rev::Operation::Retract => None,
            }
        } else {
            None
        };
        Ok(
            json!({"event":hex(&chain.current()),"version":tip.map_or(0, |node| node.version),
            "text":text,"retracted":tip.is_some_and(|node| node.retracted),"conflict":chain.conflict.is_some()}),
        )
    }

    pub(in crate::ordered_dialog::runtime2) fn group_version_target(&self, record: &Record, event: Id) -> Result<Value> {
        let Some(local) = &record.local else {
            return Ok(Value::Null);
        };
        if record.phase != Phase::Active || self.repository.revisions_layout()?.upgrade.is_none() {
            return Ok(Value::Null);
        }
        let Ok((original, base)) = self.group_revision_subject(record, event) else {
            return Ok(Value::Null);
        };
        if original.author != rev::Author::Member(LeafIdentity::from_leaf(local)?) {
            return Ok(Value::Null);
        }
        let Some(current) = self.repository.revision_roster(record.id(), record.head)? else {
            return Ok(Value::Null);
        };
        let chain = match self
            .repository
            .revision_chain(Location::Group(record.id()), event)?
        {
            Some(value) => value,
            None => Chain::new(original, Some(base))?,
        };
        let latest_audience = chain
            .tip()
            .and_then(|tip| tip.audience.as_ref())
            .or(chain.original_audience.as_ref());
        if chain.conflict.is_some()
            || chain.tip().is_some_and(|tip| tip.retracted)
            || latest_audience.is_none_or(|tag| !tag.contains(&current))
        {
            return Ok(Value::Null);
        }
        Ok(json!({"original":original,"predecessor":chain.current(),
            "version":chain.tip().map_or(1, |node| node.version + 1),"audience":current.audience}))
    }

    pub(in crate::ordered_dialog::runtime2) fn group_version_history(
        &self,
        id: Id,
        event: Id,
        offset: usize,
        cursor: Option<Id>,
    ) -> Result<Value> {
        let record = self
            .repository
            .group_record(id)?
            .context("Переписка недоступна")?;
        ensure!(record.phase != Phase::Retiring, "Идёт удаление архива");
        let row = self
            .repository
            .group_event(id, event)?
            .context("Исходное сообщение недоступно")?;
        let original = row.event.text().context("Нужна исходная текстовая строка")?;
        let reply = matches!(row.event, Application::Reply(_));
        let location = Location::Group(id);
        let chain = self.repository.revision_chain(location, event)?;
        super::super::revisions::check_version_cursor(
            &self.repository,
            location,
            event,
            chain.as_ref(),
            offset,
            cursor,
        )?;
        let length = 1 + chain.as_ref().map_or(0, |chain| chain.history().count());
        ensure!(offset < length, "Страница редакций изменилась");
        let mut rows = Vec::new();
        if offset == 0 {
            rows.push(json!({"event":hex(&event),"version":0,"text":original,"retracted":false}));
        }
        if let Some(chain) = &chain {
            for node in chain
                .history()
                .skip(offset.saturating_sub(1))
                .take(2 - rows.len())
            {
                let row = self
                    .repository
                    .group_event(id, node.event)?
                    .context("Версия недоступна")?;
                let signed = revision_source(&row.event, reply)?;
                ensure!(!row.waiting && node.matches(&chain.original, &signed.data.revision), "Источник версии изменился");
                let delivery = (!row.deliveries.is_empty()).then(|| json!({
                    "stored": row.deliveries.iter().filter(|(_, s)| *s == Delivery::Stored).count(),
                    "recipients": row.deliveries.len(),
                    "ended": row.deliveries.iter().filter(|(_, s)| matches!(s, Delivery::EpochChanged | Delivery::Expired)).count(),
                }));
                rows.push(json!({"event":hex(&node.event),"version":node.version,
                    "text":match &signed.data.revision.operation {
                        rev::Operation::Edit(text) => Some(text),
                        rev::Operation::Retract => None,
                    },
                    "retracted":matches!(signed.data.revision.operation, rev::Operation::Retract),
                    "history_disposition":node.disposition,"delivery":delivery}));
            }
        }
        super::super::revisions::version_page(
            &self.repository,
            location,
            event,
            chain.as_ref(),
            offset,
            length,
            rows,
        )
    }
}
