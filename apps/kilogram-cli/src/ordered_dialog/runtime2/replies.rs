use super::*;
use db::reading::{Point, Target};
use kilogram_protocol::{channels_v1::Kind, group_files_v1::LeafIdentity, replies_v1 as reply};
use owner::{Owner2, Purpose2, ScopedTextTurn};
use serde_json::{Value as Json, json};

pub(super) struct Preview {
    token: Id,
    scope: Target,
    binding: u64,
    event: Id,
    point: Point,
    reference: reply::Reference,
    projection: u64,
}

impl Owner2 {
    pub(super) fn capture_reply_target(
        &mut self,
        scope: Target,
        event: Id,
        version: reply::Version,
    ) -> Result<Json> {
        let (target, text, file) = match scope {
            Target::Direct(context) => {
                let c = self.repository.resolve_context(context)?.ordinal();
                let snapshot = self.snapshot(c)?;
                let (dialog, epoch) = snapshot
                    .head
                    .dialog
                    .zip(snapshot.head.epoch)
                    .context("Переписка недоступна")?;
                let reference = reply::Reference {
                    scope: reply::Scope::Direct { dialog, epoch },
                    event,
                    version,
                };
                let found = self
                    .repository
                    .direct_reply_target(c, reference, true)?
                    .context("Исходное сообщение или его версия недоступны для ответа")?;
                (
                    reply::CapturedTarget::Direct {
                        reference,
                        certificates: snapshot.spec.certs,
                    },
                    found.text,
                    found.file,
                )
            }
            Target::Room(id) => {
                let record = self
                    .repository
                    .group_record(id)?
                    .context("Переписка недоступна")?;
                let local = record
                    .local
                    .as_ref()
                    .context("Действующее участие недоступно")?;
                ensure!(
                    record.phase == db::groups::Phase::Active
                        && (record.kind()? == Kind::Group
                            || local.data.peer == record.genesis.data.creator),
                    "Ответ может отправить только действующий участник или издатель канала"
                );
                let stored = self
                    .repository
                    .group_event(id, event)?
                    .context("Сообщение недоступно")?;
                let reference = reply::Reference {
                    scope: reply::Scope::Room {
                        head: stored.event.header().head,
                    },
                    event,
                    version,
                };
                let tag = self
                    .repository
                    .revision_roster(id, record.head)?
                    .context("Состав переписки недоступен")?;
                let found = self
                    .room_reply_target(&record, record.head, reference, true)?
                    .context("Исходное сообщение или его версия недоступны для ответа")?;
                (
                    reply::CapturedTarget::Room {
                        reference,
                        audience: tag.audience,
                        leaf: LeafIdentity::from_leaf(local)?,
                    },
                    found.text,
                    found.file,
                )
            }
        };
        Ok(json!({"target":target,"text":excerpt(text),"file":file}))
    }

    pub(super) fn direct_reply_status(
        &mut self,
        c: u8,
        request: [u8; 16],
        text: &reply::Text,
    ) -> Result<Json> {
        let Some((receipt, body)) = self.repository.request_body(c, request)? else {
            return Ok(json!({"state":"absent"}));
        };
        ensure!(
            body == db::HistoryBody::Reply(db::HistoryReply::from_reply(text)?),
            "RequestIdConflict: идентификатор ответа уже связан с другим запросом"
        );
        let retired = self.repository.direct_reply_retired(c, request)?;
        let state = match (receipt.event, retired) {
            (_, true) => "terminal",
            (Some(_), false) => "event",
            (None, false) => "queued",
        };
        Ok(
            json!({"state":state,"event":receipt.event.map(|event|hex(&event)),
            "queue_sequence":receipt.queue_sequence,"delivery":self.repository.request_delivery(c, request)?}),
        )
    }

    pub(super) fn queue_direct_reply(
        &mut self,
        c: u8,
        request: [u8; 16],
        target: reply::CapturedTarget,
        body: String,
    ) -> Result<Json> {
        let reply::CapturedTarget::Direct {
            reference,
            certificates,
        } = target
        else {
            anyhow::bail!("Вид переписки изменился");
        };
        let text = reply::Text {
            target: reference,
            body,
        };
        let status = self.direct_reply_status(c, request, &text)?;
        if status["state"] != "absent" {
            return Ok(status);
        }
        let (snapshot, current) = self.require(c, false)?;
        if snapshot.spec.certs != certificates
            || self
                .repository
                .direct_reply_target(c, reference, true)?
                .is_none()
            || self.current_reply_support(&snapshot, &current).is_err()
        {
            // This branch has not submitted a writer operation. An ambiguous
            // commit failure below never produces this definitive status.
            return Ok(json!({"state":"refused"}));
        }
        self.commit(
            &snapshot,
            db::RuntimeOperation::QueueReply {
                context: c,
                fence: snapshot.fence(now()?),
                request,
                reply: db::HistoryReply::from_reply(&text)?,
            },
            Purpose2::Local,
            (0, 0),
        )?;
        if db::scoped_context_index(c).is_some() {
            self.scoped_text_turn = Some(ScopedTextTurn::Send(c));
        }
        self.direct_reply_status(c, request, &text)
    }

    fn resolve_reply_preview(
        &mut self,
        scope: Target,
        event: Id,
    ) -> Result<Option<(Point, reply::Reference, String, bool)>> {
        let (location, reference) = match scope {
            Target::Direct(context) => {
                let c = self.repository.resolve_context(context)?.ordinal();
                let Some(row) = self.repository.history_point(c, event)? else {
                    return Ok(None);
                };
                (db::revisions::Location::Contact(c), row.reply)
            }
            Target::Room(id) => {
                let Some(row) = self.repository.group_event(id, event)? else {
                    return Ok(None);
                };
                if row.waiting {
                    return Ok(None);
                }
                let db::groups::Application::Reply(reply) = row.event else {
                    return Ok(None);
                };
                (
                    db::revisions::Location::Group(id),
                    Some(reply.data.text.target),
                )
            }
        };
        let Some(target) = reference else {
            return Ok(None);
        };
        let chain = self.repository.revision_chain(location, event)?;
        if chain.as_ref().is_some_and(|chain| {
            chain.conflict.is_some() || chain.tip().is_some_and(|node| node.retracted)
        }) {
            return Ok(None);
        }
        match location {
            db::revisions::Location::Contact(c) => Ok(self
                .repository
                .direct_reply_target(c, target, false)?
                .map(|found| (Point::Direct(found.point), target, found.text, found.file))),
            db::revisions::Location::Group(id) => {
                let record = self
                    .repository
                    .group_record(id)?
                    .context("Переписка недоступна")?;
                let row = self
                    .repository
                    .group_event(id, event)?
                    .context("Ответ недоступен")?;
                Ok(self
                    .room_reply_target(&record, row.event.header().head, target, false)?
                    .map(|found| (Point::Room(found.position), target, found.text, found.file)))
            }
        }
    }

    pub(super) fn preview_reply(&mut self, scope: Target, binding: u64, event: Id) -> Result<Json> {
        self.reply_preview = None;
        let projection = self.repository.projection_generation();
        let Some((point, reference, text, file)) = self.resolve_reply_preview(scope, event)? else {
            return Ok(json!({"state":"unavailable","projection":projection}));
        };
        self.repository.reading_point(scope, binding, point)?;
        let token = shared_admin::random()?;
        self.reply_preview = Some(Preview {
            token,
            scope,
            binding,
            event,
            point,
            reference,
            projection,
        });
        Ok(
            json!({"state":"available","text":excerpt(text),"file":file,"version":reference.version,"token":hex(&token),"projection":projection}),
        )
    }

    pub(super) fn reply_preview_point(
        &mut self,
        scope: Target,
        binding: u64,
        token: Id,
    ) -> Result<Point> {
        let preview = self
            .reply_preview
            .take()
            .context("Предпросмотр ответа изменился")?;
        ensure!(
            preview.scope == scope && preview.binding == binding && preview.token == token,
            "Предпросмотр ответа изменился"
        );
        ensure!(
            preview.projection == self.repository.projection_generation(),
            "История изменилась. Откройте предпросмотр заново."
        );
        let (point, reference, _, _) = self
            .resolve_reply_preview(scope, preview.event)?
            .context("Исходное сообщение недоступно")?;
        ensure!(
            preview.reference == reference && preview.point.event() == point.event(),
            "Исходное сообщение изменилось"
        );
        Ok(point)
    }
}

fn excerpt(mut text: String) -> String {
    let mut end = text.len().min(256);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}
