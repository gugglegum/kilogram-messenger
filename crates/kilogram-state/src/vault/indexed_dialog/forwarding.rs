//! The one account-local forwarding slot. Forwarding never adds a peer payload.
use super::{
    AccountOperation, CommitInput, CommitReport, Error, Id, Key, Namespace, Result,
    RuntimeOperation, RuntimeRepository, Work, attachments::AttachmentChange, contacts,
    group_attachments, groups, history_types, reading,
};
use kilogram_protocol::{channels_v1 as channel, groups_v1 as group, replies_v1::Version};
use redb::ReadableTable;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const CAP: usize = 16 * 1024;
pub(super) const PREPAID: u64 = CAP as u64 + 1097;
pub const PREVIEW_SECONDS: u64 = 10 * 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Selection {
    Current(Version),
    Retained(Version),
    File { object: Id, revision: u64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub target: reading::Target,
    pub event: Id,
    pub selection: Selection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Destination {
    Direct {
        target: contacts::ContextRef,
        ordinal: u8,
        peer: Id,
        consent: Id,
    },
    Group {
        id: Id,
        head: group::Head,
        leaf: Id,
    },
    Channel {
        id: Id,
        audience: channel::Audience,
        leaf: Id,
    },
}

impl Destination {
    pub fn room(self) -> Option<Id> {
        match self {
            Self::Direct { .. } => None,
            Self::Group { id, .. } | Self::Channel { id, .. } => Some(id),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FileDraft {
    pub object: Id,
    pub attachment: Id,
    pub size: u64,
    pub revision: u64,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum Content {
    Text(String),
    File {
        name: String,
        digest: Id,
        draft: FileDraft,
    },
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Prepared {
    pub capture: Id,
    pub request: group::RequestId,
    pub source: Source,
    pub destination: Destination,
    pub content: Content,
    pub preview_version: Option<u8>,
    pub reply: bool,
    /// None is a reserved, unfinished import.
    pub expires: Option<u64>,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct Accepted {
    pub intent_revision: u64,
    pub capture: Id,
    pub request: group::RequestId,
    pub destination: Destination,
    pub intent: Id,
    pub event: Option<Id>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    Empty,
    Prepared(Prepared),
    Accepted(Accepted),
    Retiring {
        destination: Destination,
        draft: FileDraft,
        failed: bool,
        preparation_error: Option<(Id, PreparationError)>,
    },
    Failed {
        capture: Id,
        error: PreparationError,
    },
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum PreparationError {
    Interrupted,
    FileUnavailable,
    WorkerBusy,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    incarnation: Id,
    pub revision: u64,
    pub phase: Phase,
}

impl Slot {
    pub fn file_reservation(&self) -> Option<FileDraft> {
        match &self.phase {
            Phase::Prepared(Prepared {
                content: Content::File { draft, .. },
                ..
            })
            | Phase::Retiring { draft, .. } => Some(*draft),
            _ => None,
        }
    }

    pub fn owns(&self, object: Id) -> bool {
        self.file_reservation()
            .is_some_and(|draft| draft.object == object)
    }
}

#[derive(Serialize)]
pub enum FileChange {
    Direct(AttachmentChange),
    Room(group_attachments::Change),
}

#[derive(Serialize)]
pub enum Change {
    Prepare {
        prepared: Prepared,
        reserve: Option<FileChange>,
    },
    Finish {
        file: FileChange,
        expires: u64,
    },
    Cancel {
        file: Option<FileChange>,
        error: Option<PreparationError>,
    },
    Removed {
        file: FileChange,
        failed: bool,
    },
    Dismiss,
}

#[derive(Clone, Serialize)]
pub enum RoomIntent {
    Group(group_attachments::Intent),
    Channel(
        channel::PublicationIntent,
        Option<group_attachments::Intent>,
    ),
}

/// Only ordinary new originals and the forwarding lifecycle share this commit.
#[derive(Serialize)]
pub enum Commit {
    Slot {
        revision: u64,
        change: Change,
    },
    Direct {
        revision: u64,
        operation: Box<RuntimeOperation>,
    },
    Room {
        revision: u64,
        operation: Box<AccountOperation>,
        remember: Option<RoomIntent>,
    },
}

fn key() -> Result<Key> {
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Account,
        history_types::hash_parts(b"kg:forward-slot/v1", &[]),
    )
}

impl RuntimeRepository {
    pub fn forwarding_enabled(&self) -> bool {
        self.store.root.layout.forwarding()
    }

    pub fn forwarding_slot(&mut self) -> Result<Slot> {
        if !self.store.root.layout.forwarding() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let incarnation = self.store.root.incarnation;
        decode(self.store.get(key()?)?, incarnation)
    }

    pub fn commit_forward(
        &mut self,
        expected: u64,
        id: Id,
        operation: Commit,
        gate: &mut dyn FnMut() -> Result<()>,
    ) -> Result<CommitReport> {
        let bound = match &operation {
            Commit::Direct { operation, .. } => {
                operation.bound()?;
                super::MAX_PLAN
            }
            Commit::Room { operation, .. } => super::contacts_runtime::operation_cap(operation),
            Commit::Slot { .. } => 2 * CAP,
        };
        let raw = Zeroizing::new(
            postcard::to_allocvec(&(expected, &operation))
                .map_err(|_| Error::Bound("forward operation"))?,
        );
        if raw.len() > bound {
            return Err(Error::Bound("forward operation"));
        }
        let digest = self
            .store
            .crypto
            .hash(63, b"runtime-forward-operation/v1", &raw)?;
        self.store.commit_with_gate(
            expected,
            id,
            digest,
            CommitInput::Forward(Box::new(operation)),
            raw.len() * 3 + CAP,
            Some(gate),
        )
    }
}

fn decode(raw: Option<Vec<u8>>, incarnation: Id) -> Result<Slot> {
    let raw = Zeroizing::new(raw.ok_or(Error::Integrity("missing forwarding slot"))?);
    if raw.len() > CAP {
        return Err(Error::Integrity("forwarding slot bound"));
    }
    let slot: Slot = postcard::from_bytes(&raw).map_err(|_| Error::Integrity("forwarding slot"))?;
    if slot.incarnation != incarnation
        || postcard::to_allocvec(&slot).ok().as_deref() != Some(raw.as_slice())
    {
        return Err(Error::Integrity("forwarding slot binding"));
    }
    Ok(slot)
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>>
    Work<'_, N, V>
{
    pub(super) fn initialize_forward_slot(&mut self) -> Result<()> {
        if self.get(key()?)?.is_some() {
            return Err(Error::Conflict);
        }
        self.save_forward_slot(&Slot {
            incarnation: self.root.incarnation,
            revision: 0,
            phase: Phase::Empty,
        })
    }

    fn save_forward_slot(&mut self, slot: &Slot) -> Result<()> {
        let raw = Zeroizing::new(
            postcard::to_allocvec(slot).map_err(|_| Error::Bound("forwarding slot"))?,
        );
        let reserve = CAP
            .checked_sub(raw.len())
            .ok_or(Error::Bound("forwarding slot"))?;
        self.put(key()?, &raw, reserve as u64, true)
    }

    pub(super) fn ordinary_direct_send(&mut self, operation: &RuntimeOperation) -> Result<()> {
        if self.root.layout.forwarding()
            && let RuntimeOperation::QueueFile {
                context,
                attachment,
                ..
            } = operation
            && let Some(object) = self.ordinary_file_object(*context, attachment)?
        {
            self.unreserved_forward_file(object)?;
        }
        Ok(())
    }

    pub(super) fn ordinary_account_file(&mut self, operation: &AccountOperation) -> Result<()> {
        use group_attachments::Change as Room;
        if !self.root.layout.forwarding() {
            return Ok(());
        }
        let object = match operation {
            AccountOperation::Attachments(
                AttachmentChange::FinishImport { object, .. }
                | AttachmentChange::Retire { object, .. }
                | AttachmentChange::Removed { object, .. },
            )
            | AccountOperation::GroupFile(
                Room::Ready { object, .. }
                | Room::Retire { object, .. }
                | Room::Removed { object, .. },
            ) => *object,
            AccountOperation::ChannelIntent {
                file: Some(intent), ..
            }
            | AccountOperation::GroupFile(Room::Remember(intent) | Room::CancelIntent(intent))
            | AccountOperation::GroupFileEvent {
                file: Room::Publish { intent, .. },
                ..
            }
            | AccountOperation::Channel {
                file: Some(Room::Publish { intent, .. }),
                ..
            } => intent.object,
            _ => return Ok(()),
        };
        self.unreserved_forward_file(object)
    }

    fn unreserved_forward_file(&mut self, object: Id) -> Result<()> {
        let slot = decode(self.get(key()?)?, self.root.incarnation)?;
        if slot.owns(object) {
            return Err(Error::PolicyRejected("file is reserved for forwarding"));
        }
        Ok(())
    }

    pub(super) fn forward_apply(&mut self, operation: Commit) -> Result<()> {
        let mut slot = decode(self.get(key()?)?, self.root.incarnation)?;
        let revision = match &operation {
            Commit::Slot { revision, .. }
            | Commit::Direct { revision, .. }
            | Commit::Room { revision, .. } => *revision,
        };
        if revision != slot.revision {
            return Err(Error::Conflict);
        }
        slot.phase = match operation {
            Commit::Slot { change, .. } => self.forward_slot_change(slot.phase, change)?,
            Commit::Direct { operation, .. } => {
                self.forward_direct(slot.phase, revision, *operation)?
            }
            Commit::Room {
                operation,
                remember,
                ..
            } => self.forward_room(slot.phase, revision, *operation, remember)?,
        };
        slot.revision = revision
            .checked_add(1)
            .ok_or(Error::Bound("forwarding revision"))?;
        self.save_forward_slot(&slot)
    }

    fn file_change(&mut self, change: FileChange) -> Result<()> {
        match change {
            FileChange::Direct(change) => self.account_apply(AccountOperation::Attachments(change)),
            FileChange::Room(change) => self.apply_group_file(change),
        }
    }

    fn forward_slot_change(&mut self, phase: Phase, change: Change) -> Result<Phase> {
        match (phase, change) {
            (Phase::Empty, Change::Prepare { prepared, reserve }) => {
                if prepared.capture == [0; 32] || prepared.request == [0; 16] {
                    return Err(Error::Conflict);
                }
                match (&prepared.content, reserve) {
                    (Content::Text(text), None)
                        if prepared.expires.is_some()
                            && !matches!(prepared.source.selection, Selection::File { .. })
                            && !text.trim().is_empty()
                            && text.len() <= group::MAX_TEXT => {}
                    (Content::File { draft, .. }, Some(change))
                        if prepared.expires.is_none()
                            && matches!(prepared.source.selection, Selection::File { .. })
                            && reserve_matches(prepared.destination, *draft, &change) =>
                    {
                        self.file_change(change)?
                    }
                    _ => return Err(Error::Conflict),
                }
                Ok(Phase::Prepared(prepared))
            }
            (Phase::Prepared(mut prepared), Change::Finish { file, expires })
                if prepared.expires.is_none() =>
            {
                let Content::File {
                    draft,
                    digest,
                    name,
                } = &mut prepared.content
                else {
                    return Err(Error::Conflict);
                };
                if !file_matches(prepared.destination, *draft, &file, FileStep::Finish) {
                    return Err(Error::Conflict);
                }
                match (&file, prepared.destination) {
                    (
                        FileChange::Direct(AttachmentChange::FinishImport { file, .. }),
                        Destination::Direct { target, .. },
                    ) => {
                        let descriptor = file.event(target.context)?.descriptor;
                        if descriptor.plaintext_digest != *digest
                            || descriptor.metadata.name() != name
                        {
                            return Err(Error::Conflict);
                        }
                    }
                    (FileChange::Room(group_attachments::Change::Ready { file, .. }), _) => {
                        let descriptor = file.descriptor()?;
                        if descriptor.plaintext_digest != *digest
                            || descriptor.metadata.name() != name
                        {
                            return Err(Error::Conflict);
                        }
                    }
                    _ => return Err(Error::Conflict),
                }
                self.file_change(file)?;
                draft.revision = draft.revision.checked_add(1).ok_or(Error::Conflict)?;
                prepared.expires = Some(expires);
                Ok(Phase::Prepared(prepared))
            }
            (Phase::Prepared(prepared), Change::Cancel { file, error }) => {
                match (prepared.content, file) {
                    (Content::Text(_), None) if error.is_none() => Ok(Phase::Empty),
                    (Content::File { mut draft, .. }, Some(change))
                        if file_matches(prepared.destination, draft, &change, FileStep::Retire) =>
                    {
                        self.file_change(change)?;
                        draft.revision = draft.revision.checked_add(1).ok_or(Error::Conflict)?;
                        Ok(Phase::Retiring {
                            destination: prepared.destination,
                            draft,
                            failed: false,
                            preparation_error: error.map(|error| (prepared.capture, error)),
                        })
                    }
                    _ => Err(Error::Conflict),
                }
            }
            (
                Phase::Retiring {
                    destination,
                    draft,
                    preparation_error,
                    ..
                },
                Change::Removed { file, failed },
            ) => {
                if !file_matches(destination, draft, &file, FileStep::Remove(failed)) {
                    return Err(Error::Conflict);
                }
                if failed {
                    return Ok(Phase::Retiring {
                        destination,
                        draft,
                        failed: true,
                        preparation_error,
                    });
                }
                self.file_change(file)?;
                Ok(match preparation_error {
                    Some((capture, error)) => Phase::Failed { capture, error },
                    None => Phase::Empty,
                })
            }
            (Phase::Accepted(_) | Phase::Failed { .. }, Change::Dismiss) => Ok(Phase::Empty),
            _ => Err(Error::Conflict),
        }
    }

    fn forward_direct(
        &mut self,
        phase: Phase,
        revision: u64,
        op: RuntimeOperation,
    ) -> Result<Phase> {
        let prepared = ready(phase)?;
        let Destination::Direct {
            target, ordinal, ..
        } = prepared.destination
        else {
            return Err(Error::Conflict);
        };
        if self.root.context_id(ordinal)? != target.context
            || self.runtime_request(ordinal, prepared.request)?.is_some()
        {
            return Err(Error::Conflict);
        }
        let intent = match (&op, &prepared.content) {
            (
                RuntimeOperation::Queue {
                    context,
                    request,
                    text,
                    ..
                },
                Content::Text(expected),
            ) if *context == ordinal && *request == prepared.request && text == expected => {
                history_types::hash_parts(b"kg:forward-text/v1", &[text.as_bytes()])
            }
            (
                RuntimeOperation::QueueFile {
                    context,
                    request,
                    attachment,
                    ..
                },
                Content::File { draft, .. },
            ) if *context == ordinal && *request == prepared.request => {
                self.check_forward_direct_file(ordinal, *draft, attachment)?
            }
            _ => return Err(Error::Conflict),
        };
        self.runtime_check(&op, false)?;
        self.runtime_apply(op)?;
        Ok(accept(prepared, revision, intent, None))
    }

    fn forward_room(
        &mut self,
        phase: Phase,
        revision: u64,
        operation: AccountOperation,
        remember: Option<RoomIntent>,
    ) -> Result<Phase> {
        let prepared = ready(phase)?;
        let (group, file, channel_op) = match &operation {
            AccountOperation::Groups(group) => (group, None, false),
            AccountOperation::GroupFileEvent { group, file } => (group, Some(file), false),
            AccountOperation::Channel { group, file, .. } => (group, file.as_ref(), true),
            _ => return Err(Error::Conflict),
        };
        if prepared.destination.room() != Some(group.record.id())
            || matches!(prepared.destination, Destination::Channel { .. }) != channel_op
        {
            return Err(Error::Conflict);
        }
        let receipt = group
            .request
            .filter(|receipt| receipt.id == prepared.request)
            .ok_or(Error::Conflict)?;
        let history = group
            .history
            .iter()
            .find(|row| row.event.id().ok() == Some(receipt.event))
            .ok_or(Error::Conflict)?;
        if history.event.header().request != prepared.request || history.waiting {
            return Err(Error::Conflict);
        }
        let intent = match (&prepared.content, file, &history.event) {
            (Content::Text(expected), None, groups::Application::Text(event))
                if event.data.text == *expected =>
            {
                None
            }
            (
                Content::File { draft, .. },
                Some(group_attachments::Change::Publish { intent, event }),
                groups::Application::File(_),
            ) if *event == receipt.event
                && intent.object == draft.object
                && intent.revision == draft.revision
                && intent.request == prepared.request
                && intent.group == group.record.id() =>
            {
                Some(*intent)
            }
            _ => return Err(Error::Conflict),
        };
        match (prepared.destination, remember) {
            (Destination::Group { head, leaf, .. }, remember)
                if history.event.header().member == leaf && history.event.header().head == head =>
            {
                match (intent, remember) {
                    (None, None) => {}
                    (Some(expected), Some(RoomIntent::Group(recorded))) if expected == recorded => {
                        self.apply_group_file(group_attachments::Change::Remember(recorded))?
                    }
                    _ => return Err(Error::Conflict),
                }
            }
            (
                Destination::Channel { id, audience, leaf },
                Some(RoomIntent::Channel(recorded, file)),
            ) if recorded.channel == id
                && recorded.audience == audience
                && recorded.publisher_leaf == leaf
                && recorded.request == prepared.request
                && file == intent
                && recorded.digest().ok() == Some(receipt.intent) =>
            {
                self.change_channel_intent(recorded, file, false)?;
            }
            _ => return Err(Error::Conflict),
        }
        self.account_check(&operation, false)?;
        self.account_apply(operation)?;
        Ok(accept(
            prepared,
            revision,
            receipt.intent,
            Some(receipt.event),
        ))
    }
}

fn ready(phase: Phase) -> Result<Prepared> {
    match phase {
        Phase::Prepared(prepared) if prepared.expires.is_some() => Ok(prepared),
        _ => Err(Error::Conflict),
    }
}

fn accept(prepared: Prepared, intent_revision: u64, intent: Id, event: Option<Id>) -> Phase {
    Phase::Accepted(Accepted {
        intent_revision,
        capture: prepared.capture,
        request: prepared.request,
        destination: prepared.destination,
        intent,
        event,
    })
}

fn reserve_matches(destination: Destination, draft: FileDraft, change: &FileChange) -> bool {
    match (destination, change) {
        (
            Destination::Direct { ordinal, .. },
            FileChange::Direct(AttachmentChange::ReserveImport {
                context,
                object,
                attachment,
                size,
            }),
        ) => {
            (*context, *object, *attachment, *size, 1)
                == (
                    ordinal,
                    draft.object,
                    draft.attachment,
                    draft.size,
                    draft.revision,
                )
        }
        (destination, FileChange::Room(group_attachments::Change::Reserve(copy))) => {
            destination.room() == Some(copy.scope.group)
                && (copy.object, copy.attachment, copy.size, copy.revision)
                    == (draft.object, draft.attachment, draft.size, draft.revision)
                && draft.revision == 1
                && copy.state == group_attachments::State::Importing
        }
        _ => false,
    }
}

enum FileStep {
    Finish,
    Retire,
    Remove(bool),
}

fn file_matches(
    destination: Destination,
    draft: FileDraft,
    change: &FileChange,
    step: FileStep,
) -> bool {
    use group_attachments::Change as Room;
    let (object, revision) = match (destination, change, step) {
        (
            Destination::Direct { .. },
            FileChange::Direct(AttachmentChange::FinishImport {
                object, revision, ..
            }),
            FileStep::Finish,
        )
        | (
            Destination::Direct { .. },
            FileChange::Direct(AttachmentChange::Retire { object, revision }),
            FileStep::Retire,
        )
        | (
            Destination::Direct { .. },
            FileChange::Direct(AttachmentChange::Removed { object, revision }),
            FileStep::Remove(_),
        ) => (object, revision),
        (destination, FileChange::Room(room), step) if destination.room().is_some() => {
            match (room, step) {
                (
                    Room::Ready {
                        object, revision, ..
                    },
                    FileStep::Finish,
                )
                | (Room::Retire { object, revision }, FileStep::Retire) => (object, revision),
                (
                    Room::Removed {
                        object,
                        revision,
                        cleanup_failed,
                    },
                    FileStep::Remove(failed),
                ) if *cleanup_failed == failed => (object, revision),
                _ => return false,
            }
        }
        _ => return false,
    };
    (*object, *revision) == (draft.object, draft.revision)
}
