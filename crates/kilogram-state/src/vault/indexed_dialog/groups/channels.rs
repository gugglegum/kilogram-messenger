use super::*;
use kilogram_protocol::channels_v1 as channel;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChannelState {
    pub membership: Id,
    pub cursors: group::Limited<channel::Cursor, { group::MEMBERS - 1 }>,
    pub intents: group::Limited<channel::PublicationIntent, 8>,
    pub skipped: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChannelEpoch {
    pub head: group::Head,
    pub positions: group::Limited<channel::Position, { channel::EPOCH_PUBLICATIONS }>,
    pub prefix: Option<group::Signed<channel::EpochPrefix>>,
    pub skipped: group::Limited<u32, { channel::EPOCH_PUBLICATIONS }>,
    pub waiting_decision: Option<group::Decision>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum RecoveryPrefix {
    Complete,
    UnknownSuffix,
    ConflictingDecision,
}

impl ChannelEpoch {
    /// Only the checked local epoch is used. Even a full set of positions
    /// does not displace a known different signed decision.
    pub fn recovery_prefix(&self, decision: Id) -> RecoveryPrefix {
        if self.waiting_decision.is_some() {
            return RecoveryPrefix::ConflictingDecision;
        }
        match &self.prefix {
            Some(prefix) if prefix.data.decision != decision => RecoveryPrefix::ConflictingDecision,
            Some(prefix) if prefix.data.positions == self.positions => RecoveryPrefix::Complete,
            // Ordinary publication 65 necessarily rotates to another Head.
            None if self.positions.len() == channel::EPOCH_PUBLICATIONS => RecoveryPrefix::Complete,
            _ => RecoveryPrefix::UnknownSuffix,
        }
    }

    pub fn new(head: group::Head) -> Self {
        Self {
            head,
            positions: Default::default(),
            prefix: None,
            skipped: Default::default(),
            waiting_decision: None,
        }
    }

    fn check(&self, id: Id, publisher: group::Peer) -> Result<()> {
        let expected = channel::EpochPrefix {
            channel: id,
            parent: self.head,
            decision: [0; 32],
            positions: self.positions.clone(),
        };
        expected
            .check(id, self.head, [0; 32])
            .map_err(|_| Error::Conflict)?;
        if self.skipped.windows(2).any(|pair| pair[0] >= pair[1])
            || self
                .skipped
                .iter()
                .any(|sequence| *sequence == 0 || *sequence as usize > self.positions.len())
        {
            return Err(Error::Conflict);
        }
        if let Some(prefix) = &self.prefix {
            prefix
                .verify(publisher.device, channel::PREFIX, channel::PREFIX_LIMIT)
                .map_err(|_| Error::Conflict)?;
            prefix
                .data
                .check(id, self.head, prefix.data.decision)
                .map_err(|_| Error::Conflict)?;
            if !prefix.data.positions.starts_with(&self.positions) {
                return Err(Error::Conflict);
            }
        }
        if let Some(decision) = &self.waiting_decision {
            let valid = match decision {
                group::Decision::Commit(commit) => {
                    commit.data.group == id
                        && commit
                            .verify(publisher.device, channel::ADVANCE, group::MAX_CONTROL)
                            .is_ok()
                }
                group::Decision::Close(close) => {
                    close.data.group == id
                        && close
                            .verify(publisher.device, channel::CLOSE, group::MAX_CONTROL)
                            .is_ok()
                }
            };
            if !valid || decision.parent() != self.head {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }
}

/// Updated in the same encrypted account transaction as the group snapshot,
/// application history, outbox, and optional attachment change.
#[derive(Clone, Default, Serialize)]
pub struct ChannelApply {
    pub state: Option<ChannelState>,
    pub epochs: group::Limited<ChannelEpoch, 2>,
    pub windows: Option<ChannelWindows>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reaction: Option<crate::indexed_dialog::reactions::ChannelChange>,
}

pub type ChannelWindows = group::Limited<channel::WindowExhausted, { group::MEMBERS - 1 }>;

fn windows_key(id: Id) -> Result<Key> {
    scoped(
        Namespace::GroupDelivery,
        id,
        group::digest(b"channels/1/vault-exhausted", b""),
    )
}

fn state_key(id: Id) -> Result<Key> {
    scoped(
        Namespace::GroupDelivery,
        id,
        group::digest(b"channels/1/vault-state", b""),
    )
}

fn epoch_key(id: Id, head: group::Head) -> Result<Key> {
    scoped(
        Namespace::GroupDelivery,
        id,
        group::digest(b"channels/1/vault-epoch", &head.id),
    )
}

fn original_intent_key(id: Id, request: group::RequestId) -> Result<Key> {
    scoped(
        Namespace::GroupHistory,
        id,
        group::digest(b"channels/1/vault-original", &request),
    )
}

impl RuntimeRepository {
    pub fn channel_windows(&self, id: Id) -> Result<ChannelWindows> {
        self.read_groups(|work| work.read_channel_windows(id))
    }

    pub fn channel_state(&self, id: Id) -> Result<Option<ChannelState>> {
        self.read_groups(|work| work.channel_state(id))
    }

    pub fn channel_epoch(&self, id: Id, head: group::Head) -> Result<ChannelEpoch> {
        self.read_groups(|work| work.channel_epoch(id, head))
    }

    pub fn channel_original_intent(
        &self,
        id: Id,
        request: group::RequestId,
    ) -> Result<Option<channel::PublicationIntent>> {
        self.read_groups(|work| {
            work.get(original_intent_key(id, request)?)?
                .as_deref()
                .map(decode)
                .transpose()
        })
    }
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>>
    Work<'_, N, V>
{
    pub(in crate::vault::indexed_dialog) fn channel_state(
        &mut self,
        id: Id,
    ) -> Result<Option<ChannelState>> {
        self.get(state_key(id)?)?.as_deref().map(decode).transpose()
    }

    pub(in crate::vault::indexed_dialog::groups) fn read_channel_windows(&mut self, id: Id) -> Result<ChannelWindows> {
        Ok(self.get(windows_key(id)?)?.as_deref().map(decode).transpose()?.unwrap_or_default())
    }

    pub(super) fn channel_epoch(&mut self, id: Id, head: group::Head) -> Result<ChannelEpoch> {
        let epoch: ChannelEpoch = self
            .get(epoch_key(id, head)?)?
            .as_deref()
            .map(decode)
            .transpose()?
            .unwrap_or_else(|| ChannelEpoch::new(head));
        if epoch.head != head {
            return Err(Error::Integrity("channel epoch identity"));
        }
        Ok(epoch)
    }

    pub(in crate::vault::indexed_dialog) fn check_channel_apply(
        &mut self,
        operation: &Apply,
        channel_change: &ChannelApply,
    ) -> Result<()> {
        let record = &operation.record;
        if record.kind()? != channel::Kind::Channel
            || !self.root.layout.supports_channels()
        {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let id = record.id();
        let publisher = record.creator();
        let old = self.group_record(id)?;
        let prior_state = self.channel_state(id)?;
        if let Some(windows) = &channel_change.windows {
            let local = record.local.as_ref();
            let publisher_local = local.is_some_and(|leaf| leaf.data.peer == publisher);
            let unique = windows.iter().map(|window| window.reader_leaf).collect::<BTreeSet<_>>();
            if unique.len() != windows.len() || windows.iter().any(|window| {
                window.check().is_err() || if publisher_local {
                    window.earliest.epoch > record.head.epoch
                        || !record.roster.iter().any(|leaf| {
                            leaf.data.peer != publisher && leaf.data.id == window.reader_leaf
                        })
                } else {
                    local.is_none_or(|leaf| leaf.data.id != window.reader_leaf)
                        || window.requested != record.head
                }
            }) {
                return Err(Error::Conflict);
            }
        }
        if let Some(state) = &channel_change.state {
            if state.membership == [0; 32]
                || state.cursors.iter().any(|cursor| {
                    cursor.check().is_err()
                        || !record.roster.iter().any(|leaf| {
                            leaf.data.id == cursor.reader_leaf && leaf.data.peer != publisher
                        })
                })
                || state
                    .cursors
                    .iter()
                    .map(|cursor| cursor.reader_leaf)
                    .collect::<BTreeSet<_>>()
                    .len()
                    != state.cursors.len()
                || prior_state.as_ref().is_some_and(|prior| {
                    prior.intents != state.intents || prior.skipped > state.skipped
                })
            {
                return Err(Error::Conflict);
            }
        } else if old.is_none() {
            return Err(Error::Conflict);
        }
        if let Some(receipt) = &operation.request {
            let intent = prior_state
                .as_ref()
                .and_then(|state| {
                    state
                        .intents
                        .iter()
                        .find(|intent| intent.request == receipt.id)
                })
                .ok_or(Error::Conflict)?;
            if intent.digest().ok() != Some(receipt.intent) {
                return Err(Error::Conflict);
            }
            let row = operation
                .history
                .iter()
                .find(|row| row.event.id().ok() == Some(receipt.event))
                .ok_or(Error::Conflict)?;
            let content_matches = match (&intent.content, &row.event) {
                (channel::ContentIntent::Text { body_digest, .. }, Application::Text(post)) => {
                    *body_digest == group::digest(channel::PUBLICATION, post.data.text.as_bytes())
                }
                (
                    channel::ContentIntent::File {
                        descriptor_digest, ..
                    },
                    Application::File(post),
                ) => *descriptor_digest == post.data.descriptor,
                (channel::ContentIntent::Revision { intent }, Application::Revision(post)) => {
                    post.data.revision.intent().ok() == Some(*intent)
                }
                (channel::ContentIntent::Reply { body_digest, .. }, Application::Reply(post)) => {
                    post.data.text.encode().ok().is_some_and(|body| {
                        *body_digest == group::digest(kilogram_protocol::replies_v1::CHANNEL_EVENT, &body)
                    })
                }
                (channel::ContentIntent::ReplyRevision { intent }, Application::ReplyRevision(post)) => {
                    post.data.revision.intent().ok() == Some(*intent)
                }
                _ => false,
            };
            if !content_matches
                || row.event.header().member != intent.publisher_leaf
                || row.event.header().request != intent.request
                || row.event.header().head != record.head
            {
                return Err(Error::Conflict);
            }
        }
        for epoch in channel_change.epochs.iter() {
            if epoch.head != record.head && old.as_ref().is_none_or(|old| epoch.head != old.head) {
                return Err(Error::Conflict);
            }
            epoch.check(id, record.creator_at(epoch.head))?;
            let existing = self.channel_epoch(id, epoch.head)?;
            if !epoch.positions.starts_with(&existing.positions)
                || epoch.positions.len() > existing.positions.len() + 1
                || !epoch.skipped.starts_with(&existing.skipped)
                || existing
                    .prefix
                    .as_ref()
                    .is_some_and(|prefix| epoch.prefix.as_ref() != Some(prefix))
                || existing
                    .waiting_decision
                    .as_ref()
                    .is_some_and(|decision| epoch.waiting_decision.as_ref() != Some(decision))
            {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn apply_channel(
        &mut self, operation: Apply, change: ChannelApply,
    ) -> Result<()> {
        self.apply_channel_with_retained_boundary(operation, change, None)
    }

    pub(super) fn apply_channel_with_retained_boundary(
        &mut self, operation: Apply, change: ChannelApply, preserve: Option<group::Head>,
    ) -> Result<()> {
        let id = operation.record.id();
        let prior = self.group_record(id)?;
        if let Some(digest) = operation.retire_transition {
            let old = prior.as_ref().ok_or(Error::Conflict)?;
            let parent = old
                .transitions
                .iter()
                .find(|entry| entry.2 == digest)
                .ok_or(Error::Conflict)?
                .0;
            self.remove_channel_epoch(id, parent)?;
        }
        if let Some(old) = &prior
            && old.head != operation.record.head
            && preserve != Some(old.head)
            && !operation
                .record
                .transitions
                .iter()
                .any(|entry| entry.0 == old.head)
            && operation.record.creator_history.newest_child() != Some(operation.record.head)
            && !operation
                .record
                .closure
                .as_ref()
                .is_some_and(|close| close.data.parent == old.head)
        {
            self.remove_channel_epoch(id, old.head)?;
        }
        let mut state = change.state;
        if let Some(receipt) = &operation.request {
            let value = match state.take() {
                Some(next) => next,
                None => self.channel_state(id)?.ok_or(Error::Conflict)?,
            };
            let mut value = value;
            let intent = value
                .intents
                .iter()
                .find(|intent| intent.request == receipt.id)
                .ok_or(Error::Conflict)?;
            self.put(
                original_intent_key(id, receipt.id)?,
                &encode(intent)?,
                0,
                true,
            )?;
            value.intents.retain(|intent| intent.request != receipt.id);
            state = Some(value);
        }
        if let Some(state) = state {
            self.put(state_key(id)?, &encode(&state)?, 0, true)?;
        }
        for epoch in change.epochs.iter() {
            if self.root.layout.supports_revisions() && !epoch.skipped.is_empty() {
                let old = self.channel_epoch(id, epoch.head)?;
                for sequence in epoch.skipped.iter().filter(|sequence|!old.skipped.contains(sequence)) {
                    let index = sequence.checked_sub(1).ok_or(Error::Conflict)? as usize;
                    let position = epoch.positions.get(index).ok_or(Error::Conflict)?;
                    self.note_channel_skip_revision_dependency(id, position.event, false)?;
                }
            }
            self.put(epoch_key(id, epoch.head)?, &encode(epoch)?, 0, true)?;
        }
        if let Some(windows) = change.windows {
            let key = windows_key(id)?;
            if !windows.is_empty() {
                self.put(key, &encode(&windows)?, 0, true)?;
            } else if self.get(key)?.is_some() {
                self.remove(key)?;
            }
        }
        self.apply_channel_reaction(&operation.record, prior.as_ref(), change.reaction)?;
        self.group_apply(operation)
    }

    pub(super) fn remove_channel_original(
        &mut self,
        id: Id,
        request: group::RequestId,
    ) -> Result<()> {
        let destination = original_intent_key(id, request)?;
        if self.get(destination)?.is_some() {
            self.remove(destination)?;
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn change_channel_intent(
        &mut self,
        intent: channel::PublicationIntent,
        file: Option<group_attachments::Intent>,
        cancel: bool,
    ) -> Result<()> {
        let id = intent.channel;
        let record = self.group_record(id)?.ok_or(Error::Conflict)?;
        let mut state = self.channel_state(id)?.ok_or(Error::Conflict)?;
        if !self.root.layout.supports_channels()
            || record.kind()? != channel::Kind::Channel
            || !record.local.as_ref().is_some_and(|leaf| {
                leaf.data.peer == record.creator()
                    && leaf.data.id == intent.publisher_leaf
            })
            || self.get(request_key(id, intent.request)?)?.is_some()
        {
            return Err(Error::Conflict);
        }
        let prior = state
            .intents
            .iter()
            .find(|old| old.request == intent.request);
        if cancel {
            if prior != Some(&intent) {
                return Err(Error::Conflict);
            }
            state.intents.retain(|old| old.request != intent.request);
        } else {
            if record.phase != Phase::Active
                || channel::Audience::new(state.membership, &record.roster).ok()
                    != Some(intent.audience)
                || prior.is_some_and(|old| old != &intent)
            {
                return Err(Error::Conflict);
            }
            if prior.is_none() {
                state
                    .intents
                    .push(intent.clone())
                    .map_err(|_| Error::Quota)?;
            }
        }
        match (&intent.content, file) {
            (channel::ContentIntent::Text { .. }, None) => {}
            (channel::ContentIntent::Revision { .. }, None) if self.root.layout.supports_revisions() => {}
            (channel::ContentIntent::Reply { .. } | channel::ContentIntent::ReplyRevision { .. }, None)
                if self.root.layout.replies() => {}
            (
                channel::ContentIntent::File {
                    object, revision, ..
                },
                Some(file),
            ) if *object == file.object
                && *revision == file.revision
                && file.group == id
                && intent.request == file.request
                && file.head.epoch == u64::MAX
                && file.head.id == intent.audience.revision =>
            {
                self.apply_group_file(if cancel {
                    group_attachments::Change::CancelIntent(file)
                } else {
                    group_attachments::Change::Remember(file)
                })?;
            }
            _ => return Err(Error::Conflict),
        }
        self.put(state_key(id)?, &encode(&state)?, 0, true)
    }

    pub(super) fn remove_channel_epoch(&mut self, id: Id, head: group::Head) -> Result<()> {
        let key = epoch_key(id, head)?;
        if self.root.layout.supports_revisions() {
            let epoch = self.channel_epoch(id,head)?;
            for sequence in epoch.skipped.iter() {
                let index = sequence.checked_sub(1).ok_or(Error::Conflict)? as usize;
                let position = epoch.positions.get(index).ok_or(Error::Conflict)?;
                self.note_channel_skip_revision_dependency(id,position.event,true)?;
            }
        }
        if self.get(key)?.is_some() {
            self.remove(key)?;
        }
        Ok(())
    }

    pub(super) fn remove_channel_state(&mut self, id: Id) -> Result<()> {
        for key in [state_key(id)?, windows_key(id)?] {
            if self.get(key)?.is_some() {
                self.remove(key)?;
            }
        }
        Ok(())
    }
}
