use super::{
    attachments::ForwardSourceFile,
    owner::{Owner2, ScopedTextTurn},
    *,
};
use db::forwarding::{
    Change, Commit, Content, Destination, Phase, Prepared, Selection, Slot, Source,
};
use db::reading::Target;
use db::revisions::{HistoryDisposition, Location};
use kilogram_protocol::{replies_v1::Version, revisions_v1::Operation};
use serde_json::json;

impl Owner2 {
    pub(super) fn forward_reserved_object(&mut self) -> Result<Option<Id>> {
        if self.repository.forwarding_enabled() {
            return Ok(self
                .repository
                .forwarding_slot()?
                .file_reservation()
                .map(|draft| draft.object));
        }
        Ok(None)
    }

    pub(super) fn capture_forward_destination(&mut self, target: Target) -> Result<Destination> {
        match target {
            Target::Direct(target) => {
                let ordinal = self.repository.resolve_context(target)?.ordinal();
                let (snapshot, current) = self.require(ordinal, false)?;
                ensure!(snapshot.context_ref == Some(target), "Переписка изменилась");
                let peer = snapshot
                    .profile
                    .peer
                    .as_ref()
                    .context("Собеседник недоступен")?
                    .certificate;
                Ok(Destination::Direct {
                    target,
                    ordinal,
                    peer,
                    consent: current.consent.reference(),
                })
            }
            Target::Room(id) => self.capture_forward_room(id),
        }
    }

    fn check_forward_destination(&mut self, destination: Destination) -> Result<()> {
        let target = match destination {
            Destination::Direct { target, .. } => Target::Direct(target),
            Destination::Group { id, .. } | Destination::Channel { id, .. } => Target::Room(id),
        };
        ensure!(
            self.capture_forward_destination(target)? == destination,
            "Назначение изменилось. Подтвердите заново"
        );
        Ok(())
    }

    pub(super) fn change_forward(&mut self, revision: u64, change: Change) -> Result<()> {
        let generation = self.repository.generation();
        let result = self.repository.commit_forward(
            generation,
            shared_admin::random()?,
            Commit::Slot { revision, change },
            &mut || Ok(()),
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
        }
        result?;
        Ok(())
    }

    pub(super) fn prepare_forward(
        &mut self,
        revision: u64,
        capture: Id,
        source: Source,
        destination: Destination,
    ) -> Result<serde_json::Value> {
        let slot = self.repository.forwarding_slot()?;
        if let Phase::Prepared(old) = &slot.phase
            && old.capture == capture
            && old.source == source
            && old.destination == destination
        {
            return self.forward_status();
        }
        ensure!(
            slot.revision == revision && matches!(slot.phase, Phase::Empty),
            "Сначала завершите предыдущую пересылку"
        );
        self.check_forward_destination(destination)?;
        let request = shared_admin::random()?;
        if matches!(source.selection, Selection::File { .. }) {
            let file = self.forward_source_file(source)?;
            self.prepare_forward_file(revision, capture, request, source, destination, file)?;
        } else {
            let (text, version, reply) = self.forward_source_text(source)?;
            self.change_forward(
                revision,
                Change::Prepare {
                    prepared: Prepared {
                        capture,
                        request,
                        source,
                        destination,
                        content: Content::Text(text),
                        preview_version: Some(version),
                        reply,
                        expires: Some(forward_deadline()?),
                    },
                    reserve: None,
                },
            )?;
        }
        self.forward_status()
    }

    pub(super) fn send_forward(&mut self, revision: u64, capture: Id) -> Result<serde_json::Value> {
        let slot = self.repository.forwarding_slot()?;
        if let Phase::Accepted(receipt) = &slot.phase
            && receipt.capture == capture
            && receipt.intent_revision == revision
        {
            return self.forward_status();
        }
        let Phase::Prepared(prepared) = slot.phase else {
            anyhow::bail!("Подготовка пересылки недоступна")
        };
        ensure!(
            slot.revision == revision && prepared.capture == capture,
            "Намерение пересылки изменилось"
        );
        let expires = prepared.expires.context("Файл ещё готовится")?;
        ensure!(
            now()? < expires,
            "Предпросмотр истёк. Подготовьте пересылку заново"
        );
        self.check_forward_destination(prepared.destination)?;
        match &prepared.content {
            Content::Text(text) => ensure!(
                self.forward_source_text(prepared.source)?.0 == *text,
                "Исходная версия изменилась"
            ),
            Content::File { digest, .. } => ensure!(
                self.forward_source_file(prepared.source)?.digest() == *digest,
                "Исходная копия изменилась"
            ),
        }
        if let Destination::Direct { ordinal, .. } = prepared.destination {
            let (snapshot, current) = self.require(ordinal, false)?;
            let fence = snapshot.fence(now()?);
            let op = match prepared.content {
                Content::Text(text) => db::RuntimeOperation::Queue {
                    context: ordinal,
                    fence,
                    request: prepared.request,
                    text,
                },
                Content::File { draft, .. } => {
                    let proof = self.current_file_feature(&snapshot, &current)?;
                    let copy = self.file_copy(ordinal, draft.object)?;
                    ensure!(
                        copy.revision == draft.revision && copy.attachment == draft.attachment,
                        "Подготовленный файл изменился"
                    );
                    let db::AttachmentState::Ready(file) = copy.state else {
                        anyhow::bail!("Файл не готов")
                    };
                    let descriptor = file.event(snapshot.head.context)?.descriptor;
                    let attachment = db::HistoryAttachment::from_event(
                        &kilogram_protocol::attachments_v1::FileEvent1 {
                            descriptor,
                            feature_proof: proof,
                        },
                    )?;
                    db::RuntimeOperation::QueueFile {
                        context: ordinal,
                        fence,
                        request: prepared.request,
                        attachment,
                    }
                }
            };
            self.commit_forward_direct(&snapshot, op, revision, expires)?;
            if db::scoped_context_index(ordinal).is_some() {
                self.scoped_text_turn = Some(ScopedTextTurn::Send(ordinal));
            }
        } else {
            self.send_forward_room(revision, expires, &prepared)?;
        }
        self.forward_status()
    }

    pub(super) fn cancel_forward(
        &mut self,
        revision: u64,
        capture: Option<Id>,
    ) -> Result<serde_json::Value> {
        let slot = self.repository.forwarding_slot()?;
        ensure!(slot.revision == revision, "Намерение пересылки изменилось");
        match &slot.phase {
            Phase::Prepared(prepared) if Some(prepared.capture) == capture => {
                match prepared.content {
                    Content::Text(_) => self.change_forward(
                        revision,
                        Change::Cancel {
                            file: None,
                            error: None,
                        },
                    )?,
                    Content::File { draft, .. } => {
                        self.cancel_forward_file(revision, prepared.destination, draft, None)?
                    }
                }
            }
            Phase::Retiring {
                destination, draft, ..
            } if capture.is_none() => self.remove_forward_file(revision, *destination, *draft)?,
            _ => anyhow::bail!("Нет непринятой пересылки для отмены"),
        }
        self.forward_status()
    }

    pub(super) fn dismiss_forward(
        &mut self,
        revision: u64,
        capture: Id,
    ) -> Result<serde_json::Value> {
        let slot = self.repository.forwarding_slot()?;
        let expected = match slot.phase {
            Phase::Accepted(accepted) => Some(accepted.capture),
            Phase::Failed { capture, .. } => Some(capture),
            _ => None,
        };
        ensure!(
            slot.revision == revision && expected == Some(capture),
            "Результат пересылки изменился"
        );
        self.change_forward(revision, Change::Dismiss)?;
        self.forward_status()
    }

    pub(super) fn forward_status(&mut self) -> Result<serde_json::Value> {
        let mut slot = self.repository.forwarding_slot()?;
        if self.recover_forward_import(&slot)? {
            slot = self.repository.forwarding_slot()?;
        }
        self.forward_slot_view(slot)
    }

    fn forward_slot_view(&mut self, slot: Slot) -> Result<serde_json::Value> {
        let revision = slot.revision;
        Ok(match slot.phase {
            Phase::Empty => json!({"revision":revision,"state":"empty"}),
            Phase::Prepared(prepared) => {
                let state = match prepared.expires {
                    None => "preparing",
                    Some(expires) if now()? >= expires => "expired",
                    Some(_) => "prepared",
                };
                let content = match prepared.content {
                    Content::Text(text) => json!({"text":text}),
                    Content::File { name, draft, .. } => json!({"name":name,"size":draft.size}),
                };
                let (target, recipients, destination_changed) = match prepared.destination {
                    Destination::Direct { target, .. } => (Target::Direct(target), None, false),
                    Destination::Group { id, .. } | Destination::Channel { id, .. } => {
                        let recipients = self.forward_room_recipients(prepared.destination)?;
                        let changed = recipients.is_none();
                        (Target::Room(id), recipients, changed)
                    }
                };
                json!({"revision":revision,"state":state,"capture":hex(&prepared.capture),
                    "request":hex(&prepared.request),"source":prepared.source,
                    "target":target,"recipients":recipients,"destination_changed":destination_changed,"content":content,
                    "preview_version":prepared.preview_version,"reply":prepared.reply})
            }
            Phase::Accepted(accepted) => {
                let (event, delivered) = if let Destination::Direct {
                    ordinal, target, ..
                } = accepted.destination
                {
                    let recovered = if self
                        .repository
                        .resolve_context(target)
                        .is_ok_and(|resolved| resolved.ordinal() == ordinal)
                    {
                        self.repository.request_body(ordinal, accepted.request)?
                    } else {
                        None
                    };
                    let event = recovered.as_ref().and_then(|(outcome, _)| outcome.event);
                    let delivered = recovered.is_some()
                        && self
                            .repository
                            .request_delivery(ordinal, accepted.request)?
                            == Some(2);
                    (event, delivered)
                } else {
                    let row = match (accepted.destination.room(), accepted.event) {
                        (Some(room), Some(event)) => self.repository.group_event(room, event)?,
                        _ => None,
                    };
                    let delivered = row.is_some_and(|row| {
                        !row.deliveries.is_empty()
                            && row.deliveries.iter().all(|(_, delivery)| {
                                *delivery == kilogram_protocol::groups_v1::Delivery::Stored
                            })
                    });
                    (accepted.event, delivered)
                };
                json!({"revision":revision,"state":"accepted","capture":hex(&accepted.capture),
                    "request":hex(&accepted.request),"event":event.map(|id|hex(&id)), "delivered":delivered})
            }
            Phase::Retiring { failed, .. } => {
                json!({"revision":revision,"state":"retiring","cleanup_failed":failed})
            }
            Phase::Failed { capture, error } => {
                use db::forwarding::PreparationError::*;
                let error = match error {
                    Interrupted => "Подготовка была прервана. Можно выбрать файл заново.",
                    FileUnavailable => "Не удалось прочитать или подготовить проверенную копию.",
                    WorkerBusy => "Очередь файлов была занята. Попробуйте снова.",
                };
                json!({"revision":revision,"state":"failed","capture":hex(&capture),"preparation_error":error})
            }
        })
    }

    fn forward_source_text(&mut self, source: Source) -> Result<(String, u8, bool)> {
        let (version, retained) = match source.selection {
            Selection::Current(version) => (version, false),
            Selection::Retained(version) => (version, true),
            Selection::File { .. } => anyhow::bail!("Выберите текстовую строку"),
        };
        let (location, original, reply) = match source.target {
            Target::Direct(target) => {
                let ordinal = self.repository.resolve_context(target)?.ordinal();
                let row = self
                    .repository
                    .history_point(ordinal, source.event)?
                    .context("Исходное сообщение недоступно")?;
                ensure!(
                    !row.revision && row.attachment.is_none(),
                    "Выберите исходную текстовую строку"
                );
                (Location::Contact(ordinal), row.text, row.reply.is_some())
            }
            Target::Room(id) => {
                let row = self
                    .repository
                    .group_event(id, source.event)?
                    .filter(|row| !row.waiting)
                    .context("Исходное сообщение недоступно")?;
                let text = row
                    .event
                    .text()
                    .context("Выберите исходную текстовую строку")?;
                (
                    Location::Group(id),
                    text.to_owned(),
                    matches!(&row.event, db::groups::Application::Reply(_)),
                )
            }
        };
        let chain = self.repository.revision_chain(location, source.event)?;
        let selected = match version {
            Version::OriginalText => source.event,
            Version::Edit(event) => event,
            Version::FileCard => anyhow::bail!("Выберите текстовую версию"),
        };
        if !retained {
            ensure!(
                chain.as_ref().map_or(source.event, |chain| chain.current()) == selected
                    && chain.as_ref().is_none_or(|chain| chain.conflict.is_none()
                        && chain.tip().is_none_or(|node| !node.retracted)),
                "Исходная версия изменилась"
            );
        }
        if version == Version::OriginalText {
            return Ok((original, 0, reply));
        }
        let chain = chain.context("Выбранная версия недоступна")?;
        let node = chain
            .history()
            .find(|node| node.event == selected && node.disposition == HistoryDisposition::Applied)
            .context("Выбранная версия недоступна")?;
        let payload = match location {
            Location::Contact(ordinal) => self
                .repository
                .direct_revision_payload(ordinal, selected)?
                .context("Выбранная версия недоступна")?,
            Location::Group(id) => {
                let row = self
                    .repository
                    .group_event(id, selected)?
                    .filter(|row| !row.waiting)
                    .context("Выбранная версия недоступна")?;
                match (row.event, reply) {
                    (db::groups::Application::Revision(signed), false)
                    | (db::groups::Application::ReplyRevision(signed), true) => {
                        signed.data.revision
                    }
                    _ => anyhow::bail!("Выбранная версия относится к другой строке"),
                }
            }
        };
        ensure!(
            node.matches(&chain.original, &payload),
            "Выбранная версия изменилась"
        );
        match payload.operation {
            Operation::Edit(text) => Ok((text, node.version, reply)),
            Operation::Retract => anyhow::bail!("У этой версии нет текста"),
        }
    }

    pub(super) fn forward_source_file(&mut self, source: Source) -> Result<ForwardSourceFile> {
        let Selection::File { object, revision } = source.selection else {
            anyhow::bail!("Выберите карточку файла")
        };
        match source.target {
            Target::Direct(target) => {
                let ordinal = self.repository.resolve_context(target)?.ordinal();
                let copy = self
                    .copy_for_event(ordinal, source.event)?
                    .context("Локальная копия недоступна")?;
                ensure!(
                    copy.object == object
                        && copy.revision == revision
                        && matches!(
                            copy.state,
                            db::AttachmentState::Verified { .. }
                                | db::AttachmentState::Outgoing { .. }
                        ),
                    "Нужна точная проверенная локальная копия"
                );
                let file = self
                    .repository
                    .history_file(ordinal, source.event)?
                    .context("Исходный файл недоступен")?
                    .event(target.context)?;
                ensure!(
                    file.descriptor.attachment_id == copy.attachment,
                    "Ссылка на копию изменилась"
                );
                Ok(ForwardSourceFile::Direct(object, file.descriptor))
            }
            Target::Room(id) => {
                let copy = self.group_copy(id, object)?;
                ensure!(
                    copy.revision == revision
                        && matches!(copy.state, db::group_attachments::State::Sent(event) | db::group_attachments::State::Verified { event, .. } if event == source.event),
                    "Нужна точная проверенная локальная копия"
                );
                let row = self
                    .repository
                    .group_event(id, source.event)?
                    .filter(|row| !row.waiting)
                    .context("Исходный файл недоступен")?;
                ensure!(
                    matches!(row.event, db::groups::Application::File(_)),
                    "Исходный файл недоступен"
                );
                let (_, descriptor) = self.group_file_descriptor(id, source.event)?;
                ensure!(
                    descriptor.attachment_id == copy.attachment,
                    "Ссылка на копию изменилась"
                );
                Ok(ForwardSourceFile::Room(object, descriptor))
            }
        }
    }
}

pub(super) fn forward_deadline() -> Result<u64> {
    now()?
        .checked_add(db::forwarding::PREVIEW_SECONDS)
        .context("Срок предпросмотра")
}
