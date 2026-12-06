use super::*;
use db::revisions::{HistoryDisposition, Location};
use kilogram_protocol::{
    group_files_v1 as group_file_v1, replies_v1 as reply, revisions_v1 as revision,
};

pub(super) enum GroupText {
    Plain(String),
    Reply(reply::Text),
}

impl GroupText {
    pub(super) fn body(&self) -> &str {
        match self {
            Self::Plain(text) => text,
            Self::Reply(text) => &text.body,
        }
    }

    pub(super) fn digest(&self, head: Head) -> Result<Id> {
        match self {
            Self::Plain(text) => Ok(send_intent_digest(head, text)),
            Self::Reply(reply) => {
                let mut input = group::encode(&head, 128)?;
                input.extend(reply.encode()?);
                Ok(group::digest(b"kg:group:reply-intent/v1", &input))
            }
        }
    }
}

pub(in crate::ordered_dialog::runtime2) struct RoomTarget {
    pub position: Position,
    pub text: String,
    pub file: bool,
}

impl Owner2 {
    pub(super) fn room_reply_route(&mut self, context: u8, payload: &Payload) -> Result<bool> {
        if !payload.requires_replies() {
            return Ok(true);
        }
        if !self.leases[context_index(context)]
            .as_ref()
            .is_some_and(|lease| super::super::group_transfer::supports_replies(&lease.connection))
        {
            return Ok(false);
        }
        let (snapshot, current) = self.require(context, true)?;
        Ok(self.current_reply_support(&snapshot, &current).is_ok())
    }
    pub(in crate::ordered_dialog::runtime2) fn send_group_reply(
        &mut self,
        id: Id,
        head: Head,
        request: group::RequestId,
        text: reply::Text,
    ) -> Result<Id> {
        self.send_group_application(id, head, request, GroupText::Reply(text))
    }

    pub(in crate::ordered_dialog::runtime2) fn group_reply_status(
        &self,
        id: Id,
        head: Head,
        request: group::RequestId,
        text: reply::Text,
    ) -> Result<Option<Id>> {
        let intent = GroupText::Reply(text).digest(head)?;
        let Some(receipt) = self.repository.group_request(id, request)? else {
            return Ok(None);
        };
        ensure!(
            receipt.intent == intent,
            "Идентификатор ответа уже связан с другим запросом"
        );
        Ok(Some(receipt.event))
    }

    pub(super) fn reply_audience(
        &mut self,
        record: &Record,
        roster: &[Peer],
        gate: &mut PublicationGate,
    ) -> Result<()> {
        let own = self.group_self_for(record)?;
        for peer in roster.iter().filter(|peer| **peer != own) {
            let carrier = self.room_context_for(record, *peer)?;
            let (snapshot, current) = self.require(carrier, false)?;
            let expires = self.current_reply_support(&snapshot, &current)?;
            gate.expires = gate.expires.min(expires);
        }
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn room_reply_target(
        &self,
        record: &Record,
        reply_head: Head,
        target: reply::Reference,
        current_version: bool,
    ) -> Result<Option<RoomTarget>> {
        let reply::Scope::Room { head } = target.scope else {
            return Ok(None);
        };
        let id = record.id();
        let Some(row) = self.repository.group_event(id, target.event)? else {
            return Ok(None);
        };
        let header = row.event.header();
        if row.waiting || row.height == 0 || header.head != head || row.event.is_revision() {
            return Ok(None);
        }
        let channel = record.kind()? == Kind::Channel;
        if !channel && reply_head != head {
            return Ok(None);
        }
        let Some(tag) = self.repository.revision_roster(id, reply_head)? else {
            return Ok(None);
        };
        let Some(local) = &record.local else {
            return Ok(None);
        };
        if !tag
            .members
            .contains(&group_file_v1::LeafIdentity::from_leaf(local)?)
        {
            return Ok(None);
        }
        let position = Position {
            epoch: head.epoch,
            height: row.height,
            event: target.event,
        };
        if record.events.binary_search(&position).is_err() {
            return Ok(None);
        }
        if let Application::File(event) = &row.event {
            if target.version != reply::Version::FileCard {
                return Ok(None);
            }
            let Some(file) = self.repository.group_file(id, target.event)? else {
                return Ok(None);
            };
            let descriptor = file.descriptor()?;
            let semantic = if channel {
                descriptor.scope.is_channel() && descriptor.scope.origin.id == tag.audience.revision
            } else {
                !descriptor.scope.is_channel() && descriptor.scope.origin == head
            };
            let author = descriptor.scope.author;
            if !semantic
                || descriptor.scope.group != id
                || event.data.scope.author != author
                || !tag.members.contains(&author)
                || tag.members.len() != file.audience.len() + 1
                || file
                    .audience
                    .iter()
                    .any(|member| *member == author || !tag.members.contains(member))
                || group_file_v1::audience_digest(&file.audience)? != descriptor.scope.audience
                || descriptor.digest()? != event.data.descriptor
            {
                return Ok(None);
            }
            return Ok(Some(RoomTarget {
                position,
                text: descriptor.metadata.name().to_owned(),
                file: true,
            }));
        }
        let Some(original) = self.repository.revision_roster(id, head)? else {
            return Ok(None);
        };
        if tag.audience != original.audience || tag.members != original.members {
            return Ok(None);
        }
        let chain = self
            .repository
            .revision_chain(Location::Group(id), target.event)?;
        if chain.as_ref().is_some_and(|chain| {
            chain.conflict.is_some() || chain.tip().is_some_and(|node| node.retracted)
        }) {
            return Ok(None);
        }
        if current_version {
            let expected = chain
                .as_ref()
                .and_then(db::revisions::Chain::tip)
                .map_or(reply::Version::OriginalText, |node| {
                    reply::Version::Edit(node.event)
                });
            if target.version != expected {
                return Ok(None);
            }
        }
        let text = match target.version {
            reply::Version::OriginalText => row
                .event
                .text()
                .context("Текст оригинала недоступен")?
                .to_owned(),
            reply::Version::Edit(edit) => {
                let Some(chain) = chain else {
                    return Ok(None);
                };
                let Some(entry) = chain.history().find(|entry| {
                    entry.event == edit && entry.disposition == HistoryDisposition::Applied
                }) else {
                    return Ok(None);
                };
                let Some(stored) = self.repository.group_event(id, edit)? else {
                    return Ok(None);
                };
                let (Application::Revision(signed) | Application::ReplyRevision(signed)) =
                    stored.event
                else {
                    return Ok(None);
                };
                if stored.waiting
                    || signed.data.revision.audience != Some(tag.audience)
                    || !entry.matches(&chain.original, &signed.data.revision)
                {
                    return Ok(None);
                }
                let revision::Operation::Edit(text) = signed.data.revision.operation else {
                    return Ok(None);
                };
                text
            }
            reply::Version::FileCard => return Ok(None),
        };
        Ok(Some(RoomTarget {
            position,
            text,
            file: false,
        }))
    }
}
