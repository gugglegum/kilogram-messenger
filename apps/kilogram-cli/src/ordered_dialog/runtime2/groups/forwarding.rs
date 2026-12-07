use super::*;
use db::forwarding::{Content, Destination, Prepared};
use serde_json::Value;

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn forward_room_recipients(
        &self,
        destination: Destination,
    ) -> Result<Option<Vec<Value>>> {
        let Some(id) = destination.room() else {
            return Ok(None);
        };
        let Some(record) = self.repository.group_record(id)? else {
            return Ok(None);
        };
        let Some(local) = &record.local else {
            return Ok(None);
        };
        let matches = match destination {
            Destination::Group { head, leaf, .. } => record.head == head && local.data.id == leaf,
            Destination::Channel { audience, leaf, .. } => {
                record.genesis.data.creator == local.data.peer
                    && local.data.id == leaf
                    && self.channel_audience(&record)? == audience
            }
            Destination::Direct { .. } => false,
        };
        if !matches || record.phase != Phase::Active {
            return Ok(None);
        }
        Ok(Some(
            record
                .roster
                .iter()
                .filter(|member| member.data.id != local.data.id)
                .map(|member| view::identity(member.data.peer))
                .collect(),
        ))
    }

    pub(in crate::ordered_dialog::runtime2) fn capture_forward_room(
        &mut self,
        id: Id,
    ) -> Result<Destination> {
        let record = self
            .repository
            .group_record(id)?
            .context("Переписка недоступна")?;
        ensure!(
            record.phase == Phase::Active && record.roster.len() >= 2,
            "Отправка недоступна"
        );
        let own = self.group_self_for(&record)?;
        let local = record
            .local
            .as_ref()
            .filter(|leaf| leaf.data.peer == own && record.roster.contains(leaf))
            .context("Устройство не состоит в переписке")?;
        let roster: Vec<_> = record
            .roster
            .iter()
            .map(|member| member.data.peer)
            .collect();
        if record.kind()? == Kind::Channel {
            ensure!(
                own == record.genesis.data.creator,
                "Публиковать может только издатель"
            );
            self.room_audience(&record, &roster, Some(own))?;
            Ok(Destination::Channel {
                id,
                audience: self.channel_audience(&record)?,
                leaf: local.data.id,
            })
        } else {
            self.room_audience(&record, &roster, None)?;
            Ok(Destination::Group {
                id,
                head: record.head,
                leaf: local.data.id,
            })
        }
    }

    pub(in crate::ordered_dialog::runtime2) fn send_forward_room(
        &mut self,
        revision: u64,
        expires: u64,
        prepared: &Prepared,
    ) -> Result<Id> {
        let id = prepared
            .destination
            .room()
            .context("Назначение не является комнатой")?;
        ensure!(
            self.capture_forward_room(id)? == prepared.destination,
            "Состав переписки изменился"
        );
        let forward = Some((revision, expires));
        match (&prepared.content, prepared.destination) {
            (Content::Text(text), Destination::Group { head, .. }) => self.plan_group_send(
                id,
                head,
                prepared.request,
                replies::GroupText::Plain(text.clone()),
                forward,
            ),
            (Content::Text(text), Destination::Channel { audience, .. }) => self.plan_channel_text(
                id,
                audience,
                prepared.request,
                prepared.capture,
                text.clone(),
                forward,
            ),
            (Content::File { draft, .. }, destination) => {
                let record = self
                    .repository
                    .group_record(id)?
                    .context("Переписка недоступна")?;
                let (scope, _) = self.group_file_scope(id, record.head)?;
                let copy = self.group_copy(id, draft.object)?;
                ensure!(
                    copy.scope == scope && destination.room() == Some(id),
                    "Состав переписки изменился"
                );
                self.plan_room_file(
                    db::group_attachments::Intent {
                        group: id,
                        head: scope.origin,
                        request: prepared.request,
                        object: draft.object,
                        revision: draft.revision,
                    },
                    forward,
                )
            }
            _ => anyhow::bail!("Назначение изменилось"),
        }
    }
}
