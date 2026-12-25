//! Group records share the authenticated Vault and its one writer.
use super::{contacts_root::ACCOUNT_OWNER, *};
use kilogram_protocol::{group_files_v1 as files, groups_v1 as group};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use zeroize::Zeroize;

mod channels;
mod creator;
mod mode;
mod origin;
mod origin_codec;
mod recovery_opening;
pub use origin::RoomOrigin;
mod legacy_conversion;
pub use legacy_conversion::{ConversionTurn, LegacyRoomConversion, LocalConversionStage, StoreLegacyConversion, LegacyConversionVote, StoreLegacyConversionVote,
    CancelLegacyConversion, FinishLegacyRoomConversion, LegacyConversionChoices,
    LegacyConversionNotice, LegacyConversionResult, ObservedLegacyConversion,
    StoreLegacyConversionChoices, StoreObservedLegacyConversion};
pub(super) use legacy_conversion::PREPARE_LIMIT as LEGACY_CONVERSION_PREPARE_LIMIT;
pub(super) use legacy_conversion::{STORE_LIMIT as LEGACY_CONVERSION_STORE_LIMIT, FINISH_LIMIT as LEGACY_CONVERSION_FINISH_LIMIT};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RoomMutation {
    Ordinary,
    RecoveryReplacement,
    LegacyConversion,
}
mod recovery;
pub use recovery::{LostMemberCandidateState, SaveLostMemberCandidate, ObservedLostMemberOffer};
pub(in crate::vault::indexed_dialog) use recovery::LOST_MEMBER_OPERATION_LIMIT;
pub use recovery::{RoomPolicyChoice, SaveRoomPolicyChoice, CandidateRenewal, CandidateRenewalAction, SaveCandidateRenewal, SaveHolderStageChoice, ApplyResumedReader, ResumeBoundary, ReaderResumeCandidate, SaveReaderResumeCandidate, ObservedResumeOffer, ObservedReaderResumeStage, PublisherResumeStage, SaveObservedResumeOffer, SaveResumeHolderVote, SaveResumePublisherStage, SaveObservedReaderResumeStage, SaveResumeReaderVote, ReaderResumeBroker, ReaderResumeBrokerEffect, UpdateReaderResumeBroker, SaveObservedResumeCheckpoints, CommittedReaderAtPublisher, CommitReaderResumeAtPublisher, HolderResumeReceipt, ApplyReaderResumeAtHolder};
pub(super) use recovery::{CANDIDATE_KEY_OPERATION_LIMIT, RESUME_READER_OPERATION_LIMIT, RESUME_STAGE_OPERATION_LIMIT, RESUME_BROKER_OPERATION_LIMIT};
pub use recovery::{ActiveCreatorContinuation, RoomCutProgress, SaveRoomCutProgress, ApplyContinuingReader, ReaderBoundary, ReaderEvidence, ReaderGap, SaveObservedReaderDecision, ActivateCreatorCandidate, CandidateConfirmation, ReadyHolderCommit,
    SaveCandidateConfirmation, SaveHolderConfirmation, SaveObservedCandidateStage, ActiveRoomRoute, CandidateIntent, CandidateKeys, CandidateProposal, ObservedCreatorOffer,
    SaveCandidateIntent, SaveHolderDirection, SaveObservedCreatorOffer, SaveRoomCandidateKeys,
    SelectedHolderDirection, LiveRoomRoute, ReadyRoomDirections, RoomIntroductionPlan, SaveRoomIntroductionPlan, RoomIntroductionPair, RoomPolicyProgress, SaveRoomIntroductionPair, SaveRoomPolicyProgress, RoomLocalDirection, SaveRoomLocalDirection, RecoveryPolicyProof, ReplaceCreator, SaveLiveRoomRoute, SavePolicy as SaveRecoveryPolicy, RoomHolderStage, StoreRoomHolderStage};
pub(super) use recovery::{LOST_MEMBER_KEY_OPERATION_LIMIT, ROOM_RECOVERY_STAGE_OP_LIMIT, LOST_MEMBER_STAGE_OPERATION_LIMIT};
pub use recovery::{LostMemberIssuerStage, LostMemberIssuerDirection, SaveLostMemberIssuerStage,
    SaveObservedLostMemberWelcome, ObservedLostMemberWelcome, ConfirmedLostMemberWelcome, ConfirmLostMemberWelcome};
pub(super) use recovery::{LOST_MEMBER_CONFIRM_OPERATION_LIMIT, LOST_MEMBER_COMMIT_OPERATION_LIMIT, LOST_MEMBER_ACTIVATE_OPERATION_LIMIT};
pub use recovery::{CommitLostMemberIssuer, CommittedLostMember, ActivateLostMember, ActiveLostMember,
    AcknowledgeLostMemberActivation, ConfirmLostMemberActivationReceipt};
pub use recovery::{LostMemberKeys, SaveLostMemberKeys, LegacyLocalSeat, StoreLegacyLocalSeat};
pub(super) use recovery::LEGACY_LOCAL_SEAT_OPERATION_LIMIT;
pub use creator::{CreatorHistory, Replacement as CreatorReplacement};
pub use channels::{ChannelApply, ChannelEpoch, ChannelState, ChannelWindows, RecoveryPrefix};

pub const GROUP_QUOTA: u64 = 160 * 1024 * 1024;
pub const RECORD_LIMIT: usize = 4;
pub const ACTIVE_LIMIT: usize = 2;
// 64 application messages with up to 3 recipients plus membership delivery.
pub const DEBT_LIMIT: usize = 232;
pub const DEBT_TERMINAL_RESERVE: usize = 8;
pub const HISTORY_LIMIT: usize = 4096;
pub const GAP_LIMIT: usize = 32;
pub const RECEIPT_LIMIT: usize = 512;
pub const OPERATION_LIMIT: usize = 512 * 1024;
const RETIRED_LIMIT: u32 = 8192;
const ARCHIVE_BATCH: usize = 16;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GroupsUpgrade {
    pub source_generation: u64,
    pub source_digest: Id,
    pub token: Id,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Layout {
    pub generation: u64,
    pub digest: Id,
    pub upgrade: Option<GroupsUpgrade>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    #[default]
    Invited,
    Joining,
    Active,
    Left,
    Removed,
    Closed,
    Conflict,
    Retiring,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub offer: group::Signed<group::Invitation>,
    pub ready: group::Limited<Id, { group::MEMBERS }>,
    pub join: Option<(
        group::Signed<group::Leaf>,
        group::Limited<u8, { group::MAX_CONTROL }>,
    )>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Frontier {
    pub member: Id,
    pub sequence: u32,
    pub event: Id,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Debt {
    pub wire_id: Id,
    pub target: group::Peer,
    pub head: group::Head,
    pub event: Option<Id>,
    pub expires: u64,
    pub membership: bool,
    pub awaiting_parent: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    pub wire_id: Id,
    pub delivery: group::Delivery,
    pub event: Option<Id>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RequestReceipt {
    pub id: group::RequestId,
    pub intent: Id,
    pub event: Id,
}
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Position {
    pub epoch: u64,
    pub height: u32,
    pub event: Id,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecordData<T> {
    pub origin: T,
    #[serde(skip)]
    pub creator_history: CreatorHistory,
    pub revision: u64,
    pub head: group::Head,
    pub roster: group::Roster,
    pub local: Option<group::Signed<group::Leaf>>,
    pub phase: Phase,
    pub pending: Option<Pending>,
    pub frontier: group::Limited<Frontier, { group::MEMBERS }>,
    pub events: group::Limited<Position, HISTORY_LIMIT>,
    pub gaps: group::Limited<Id, GAP_LIMIT>,
    pub debts: group::Limited<Debt, DEBT_LIMIT>,
    pub seen: group::Limited<Seen, RECEIPT_LIMIT>,
    pub transitions: group::Limited<(group::Head, group::Head, Id), 64>,
    pub closure: Option<group::Signed<group::Closure>>,
    pub conflict: Option<group::Decision>,
    pub unconfirmed: u32,
}

pub type Record = RecordData<RoomOrigin>;

impl Record {
    pub fn creator(&self) -> group::Peer {
        self.creator_history.latest(self.origin.first_known_creator())
    }

    pub fn creator_at(&self, head: group::Head) -> group::Peer {
        self.creator_history.at(self.origin.first_known_creator(), head)
    }

    pub fn id(&self) -> Id {
        self.origin.room()
    }

    pub fn kind(&self) -> Result<kilogram_protocol::channels_v1::Kind> {
        self.origin.kind()
    }

    pub fn can_archive(&self) -> bool {
        (matches!(self.phase, Phase::Removed | Phase::Closed | Phase::Retiring)
            || self.phase == Phase::Left && self.kind().ok() == Some(kilogram_protocol::channels_v1::Kind::Channel))
            && self.pending.is_none()
            && self.debts.is_empty()
            && self.unconfirmed == 0
    }

    fn validate(&self) -> Result<()> {
        let group = self.id();
        let title = self.origin.display_title();
        self.origin.check(self.head)?;
        self.creator_history.check(self.origin.first_known_creator(), self.head)?;
        if let Some(mode) = &self.creator_history.1 { mode.check(self)?; }
        if group == [0; 32]
            || self.revision == 0
            || self.head.id == [0; 32]
            || title.is_empty()
            || title.len() > 120
            || title.chars().any(char::is_control)
            || self
                .local
                .as_ref()
                .is_some_and(|leaf| leaf.data.group != group)
            || self.roster.iter().any(|leaf| leaf.data.group != group)
            || self
                .roster
                .iter()
                .map(|leaf| leaf.data.peer.account)
                .collect::<BTreeSet<_>>()
                .len()
                != self.roster.len()
            || self
                .roster
                .iter()
                .map(|leaf| leaf.data.peer.device)
                .collect::<BTreeSet<_>>()
                .len()
                != self.roster.len()
            || self
                .roster
                .iter()
                .map(|leaf| leaf.data.id)
                .collect::<BTreeSet<_>>()
                .len()
                != self.roster.len()
            || self
                .pending
                .as_ref()
                .is_some_and(|p| self.opening().ok() != Some(&p.offer.data.genesis))
            || self.events.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(Error::Integrity("group catalogue scope"));
        }
        if self.phase == Phase::Active
            && (self
                .local
                .as_ref()
                .is_none_or(|own| !self.roster.contains(own))
                || !self
                    .roster
                    .iter()
                    .any(|member| member.data.peer == self.creator()))
        {
            return Err(Error::Integrity("active group roster"));
        }
        let kind = self.kind()?;
        if kind == kilogram_protocol::channels_v1::Kind::Channel {
            for leaf in self.roster.iter().chain(self.local.iter()) {
                kind.check_leaf(group, self.creator(), leaf)
                    .map_err(|_| Error::Integrity("channel roster signature"))?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Application {
    Text(group::Signed<group::Event>),
    File(group::Signed<files::FileEvent>),
    Revision(group::Signed<kilogram_protocol::revisions_v1::Event>),
    Reply(group::Signed<kilogram_protocol::replies_v1::Event>),
    ReplyRevision(group::Signed<kilogram_protocol::revisions_v1::Event>),
    Reaction(group::Signed<kilogram_protocol::reactions_v1::GroupEvent>),
}

#[derive(Clone, Copy)]
enum HistoryKind { Text, File, Revision, Reply, ReplyRevision, Reaction }

#[derive(Clone, Copy)]
pub struct EventHeader<'a> {
    pub group: Id,
    pub head: group::Head,
    pub member: Id,
    pub request: group::RequestId,
    pub author: Id,
    pub sequence: u32,
    pub previous: Option<Id>,
    pub parents: &'a [Id],
}

impl Application {
    pub fn header(&self) -> EventHeader<'_> {
        match self {
            Self::Text(event) => EventHeader {
                group: event.data.group,
                head: event.data.head,
                member: event.data.member,
                request: event.data.request,
                author: event.author,
                sequence: event.data.sequence,
                previous: event.data.previous,
                parents: &event.data.parents,
            },
            Self::File(event) => EventHeader {
                group: event.data.scope.group,
                head: event.data.scope.origin,
                member: event.data.scope.author.member,
                request: event.data.request,
                author: event.author,
                sequence: event.data.sequence,
                previous: event.data.previous,
                parents: &event.data.parents,
            },
            Self::Revision(event) | Self::ReplyRevision(event) => EventHeader {
                group: event.data.group,
                head: event.data.head,
                member: event.data.member,
                request: event.data.revision.request,
                author: event.author,
                sequence: event.data.sequence,
                previous: event.data.previous,
                parents: &event.data.parents,
            },
            Self::Reaction(event) => EventHeader {
                group: event.data.group,
                head: event.data.head,
                member: event.data.member,
                request: event.data.request,
                author: event.author,
                sequence: event.data.sequence,
                previous: event.data.previous,
                parents: &event.data.parents,
            },
            Self::Reply(event) => EventHeader {
                group: event.data.group,
                head: event.data.head,
                member: event.data.member,
                request: event.data.request,
                author: event.author,
                sequence: event.data.sequence,
                previous: event.data.previous,
                parents: &event.data.parents,
            },
        }
    }

    pub fn id(&self) -> group::Result<Id> {
        match self {
            Self::Text(event) => group::event_id(event),
            Self::File(event) => files::event_id(event),
            Self::Revision(event) | Self::ReplyRevision(event) => kilogram_protocol::revisions_v1::Event::id(event),
            Self::Reply(event) => kilogram_protocol::replies_v1::event_id(event),
            Self::Reaction(event) => kilogram_protocol::reactions_v1::GroupEvent::id(event),
        }
    }

    fn kind(&self) -> HistoryKind {
        match self {
            Self::Text(_) => HistoryKind::Text,
            Self::File(_) => HistoryKind::File,
            Self::Revision(_) => HistoryKind::Revision,
            Self::Reply(_) => HistoryKind::Reply,
            Self::ReplyRevision(_) => HistoryKind::ReplyRevision,
            Self::Reaction(_) => HistoryKind::Reaction,
        }
    }

    pub fn is_revision(&self) -> bool {
        matches!(self, Self::Revision(_) | Self::ReplyRevision(_))
    }

    pub fn is_hidden(&self) -> bool {
        self.is_revision() || matches!(self, Self::Reaction(_))
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(event) => Some(&event.data.text),
            Self::Reply(event) => Some(&event.data.text.body),
            _ => None,
        }
    }
}

impl From<group::Signed<group::Event>> for Application {
    fn from(event: group::Signed<group::Event>) -> Self {
        Self::Text(event)
    }
}

#[derive(Serialize, Deserialize)]
struct LegacyHistory<T> {
    event: group::Signed<T>,
    height: u32,
    waiting: bool,
    deliveries: group::Limited<(group::Peer, group::Delivery), { group::MEMBERS }>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct History {
    pub event: Application,
    pub height: u32,
    pub waiting: bool,
    pub deliveries: group::Limited<(group::Peer, group::Delivery), { group::MEMBERS }>,
}

/// Local history projection. Origins are derived when reading the Vault.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryOrigin {
    Own,
    Incoming,
    #[default]
    Unknown,
}
impl History {
    fn decode(raw: &[u8], kind: HistoryKind) -> Result<Self> {
        let (event, height, waiting, deliveries) = match kind {
            HistoryKind::File => {
                let row: LegacyHistory<files::FileEvent> = decode(raw)?;
                (Application::File(row.event), row.height, row.waiting, row.deliveries)
            }
            HistoryKind::Text => {
                let row: LegacyHistory<group::Event> = decode(raw)?;
                (Application::Text(row.event), row.height, row.waiting, row.deliveries)
            }
            HistoryKind::Revision | HistoryKind::ReplyRevision => {
                let row: LegacyHistory<kilogram_protocol::revisions_v1::Event> = decode(raw)?;
                let event = if matches!(kind, HistoryKind::Revision) { Application::Revision(row.event) }
                    else { Application::ReplyRevision(row.event) };
                (event, row.height, row.waiting, row.deliveries)
            }
            HistoryKind::Reaction => {
                let row: LegacyHistory<kilogram_protocol::reactions_v1::GroupEvent> = decode(raw)?;
                (Application::Reaction(row.event), row.height, row.waiting, row.deliveries)
            }
            HistoryKind::Reply => {
                let row: LegacyHistory<kilogram_protocol::replies_v1::Event> = decode(raw)?;
                (Application::Reply(row.event), row.height, row.waiting, row.deliveries)
            }
        };
        Ok(Self { event, height, waiting, deliveries })
    }

    fn unconfirmed(&self) -> u32 {
        self.deliveries
            .iter()
            .filter(|(_, state)| {
                matches!(
                    state,
                    group::Delivery::Queued
                        | group::Delivery::Unknown
                        | group::Delivery::AwaitingParent
                )
            })
            .count() as u32
    }
}

#[derive(Clone, Copy, Serialize)]
pub struct HistoryDelivery {
    pub event: Id,
    pub target: group::Peer,
    pub result: group::Delivery,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect: Option<kilogram_protocol::reactions_v1::Effect>,
}

#[derive(Clone, Serialize)]
pub enum SecretChange {
    Keep,
    Replace(Vec<u8>),
    Remove,
}

impl Drop for SecretChange {
    fn drop(&mut self) {
        if let Self::Replace(bytes) = self {
            bytes.zeroize();
        }
    }
}

#[derive(Clone, Serialize)]
pub struct Apply {
    pub before: Option<u64>,
    pub record: Record,
    pub secrets: SecretChange,
    pub history: Vec<History>,
    pub abandoned: Vec<Id>,
    pub request: Option<RequestReceipt>,
    pub delivery: Vec<HistoryDelivery>,
    pub enqueue: Vec<group::Packet>,
    pub discard: Vec<Id>,
    pub retain_transition: Option<group::Signed<group::Transition>>,
    pub retire_transition: Option<Id>,
}

#[derive(Clone, Copy, Serialize)]
pub struct Archive {
    pub id: Id,
    pub head: group::Head,
    pub revision: u64,
    pub reclaim: bool,
}

const OWNER: u8 = ACCOUNT_OWNER as u8;

fn key(namespace: Namespace, id: Id) -> Result<Key> {
    Key::hash(OWNER, namespace, id)
}

pub(super) fn index_key() -> Result<Key> {
    key(
        Namespace::GroupCatalogue,
        group::digest(b"catalogue", b"v1"),
    )
}

fn retired_count_key() -> Result<Key> {
    key(
        Namespace::GroupCatalogue,
        group::digest(b"retired-count", b"v1"),
    )
}

fn retired_key(id: Id) -> Result<Key> {
    key(
        Namespace::GroupCatalogue,
        group::digest(b"retired-group", &id),
    )
}

fn scoped(namespace: Namespace, group: Id, record: Id) -> Result<Key> {
    key(
        namespace,
        kilogram_protocol::groups_v1::digest(b"vault-key", &[group, record].concat()),
    )
}
fn request_key(id: Id, request: group::RequestId) -> Result<Key> {
    scoped(
        Namespace::GroupHistory,
        id,
        group::digest(b"vault-request", &request),
    )
}

fn application_original(header: EventHeader<'_>) -> Id {
    let mut bytes = [0; 80];
    bytes[..32].copy_from_slice(&header.head.id);
    bytes[32..64].copy_from_slice(&header.member);
    bytes[64..].copy_from_slice(&header.request);
    group::digest(b"application-original-v1", &bytes)
}

fn legacy_originals_key(group: Id) -> Result<Key> {
    scoped(Namespace::GroupHistory, group, group::digest(b"legacy-originals-v1", &group))
}

fn application_original_key(header: EventHeader<'_>) -> Result<Key> {
    scoped(Namespace::GroupHistory, header.group, application_original(header))
}

#[derive(Serialize, Deserialize)]
struct LegacyOriginals {
    head: group::Head,
    originals: group::Limited<Id, { HISTORY_LIMIT + GAP_LIMIT }>,
}

fn history_key(id: Id, event: Id, kind: HistoryKind) -> Result<Key> {
    let event = match kind {
        HistoryKind::Text => event,
        HistoryKind::File => group::digest(b"vault-file-history-v1", &event),
        HistoryKind::Revision => group::digest(b"vault-revision-history-v1", &event),
        HistoryKind::Reply => group::digest(b"vault-reply-history-v1", &event),
        HistoryKind::ReplyRevision => group::digest(b"vault-reply-revision-history-v1", &event),
        HistoryKind::Reaction => group::digest(b"vault-reaction-history-v1", &event),
    };
    scoped(Namespace::GroupHistory, id, event)
}

fn sequence_key(group_id: Id, head: group::Head, member: Id, sequence: u32) -> Result<Key> {
    let mut scope = Vec::with_capacity(32 + 32 + 4);
    scope.extend_from_slice(&head.id);
    scope.extend_from_slice(&member);
    scope.extend_from_slice(&sequence.to_be_bytes());
    scoped(
        Namespace::GroupHistory,
        group_id,
        group::digest(b"vault-sequence", &scope),
    )
}
fn transition_key(group: Id, digest: Id) -> Result<Key> {
    scoped(
        Namespace::GroupDelivery,
        group,
        kilogram_protocol::groups_v1::digest(b"vault-transition", &digest),
    )
}

fn decode<T: for<'a> Deserialize<'a> + Serialize>(data: &[u8]) -> Result<T> {
    group::decode(data, MAX_VALUE).map_err(|_| Error::Integrity("group record encoding"))
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    group::encode(value, MAX_VALUE).map_err(|_| Error::Bound("group record encoding"))
}

impl RuntimeRepository {
    pub fn groups_layout(&self) -> Result<Layout> {
        if !self.store.root.layout.supports_attachments() || self.store.poisoned {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let root = &self.store.root;
        Ok(Layout {
            generation: root.generation,
            digest: *blake3::hash(&root.encode()).as_bytes(),
            upgrade: root.contacts.as_ref().and_then(|r| r.group_upgrade.clone()),
        })
    }

    pub fn group_files_layout(&self) -> Result<Layout> {
        let mut layout = self.groups_layout()?;
        layout.upgrade = self.store.root.contacts.as_ref().and_then(|r| r.group_file_upgrade.clone());
        Ok(layout)
    }

    pub fn group_files_ready(&self) -> bool {
        !self.store.poisoned && self.store.root.layout.supports_group_files()
    }

    pub fn channels_layout(&self) -> Result<Layout> {
        let mut layout = self.group_files_layout()?;
        layout.upgrade = self.store.root.contacts.as_ref().and_then(|r| r.channel_upgrade.clone());
        Ok(layout)
    }

    pub fn revisions_layout(&self) -> Result<Layout> {
        let mut layout = self.channels_layout()?;
        layout.upgrade = self.store.root.contacts.as_ref().and_then(|r| r.revision_upgrade.clone());
        Ok(layout)
    }

    pub fn scoped_identity_layout(&self) -> Result<Layout> {
        let mut layout = self.revisions_layout()?;
        layout.upgrade = self.store.root.contacts.as_ref().and_then(|r| r.scoped_upgrade.clone());
        Ok(layout)
    }

    pub(super) fn read_groups<T>(
        &self,
        read: impl FnOnce(
            &mut Work<
                '_,
                redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
                redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
            >,
        ) -> Result<T>,
    ) -> Result<T> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        if !self.store.root.layout.supports_groups() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let tx = self.store.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        read(&mut Work::new(
            &nodes,
            &values,
            &self.store.crypto,
            self.store.root.clone(),
        ))
    }

    pub fn group_records(&self) -> Result<Vec<Record>> {
        self.read_groups(|work| {
            work.group_ids()?
                .iter()
                .map(|id| {
                    work.group_record(*id)?
                        .ok_or(Error::Integrity("missing group"))
                })
                .collect()
        })
    }

    pub fn group_record(&self, id: Id) -> Result<Option<Record>> {
        self.read_groups(|work| work.group_record(id))
    }

    pub fn group_retired(&self, id: Id) -> Result<bool> {
        self.read_groups(|work| Ok(work.get(retired_key(id)?)?.is_some()))
    }

    pub fn group_secrets(&self, id: Id) -> Result<Option<Zeroizing<Vec<u8>>>> {
        self.read_groups(|work| {
            Ok(work
                .get(key(Namespace::GroupSecrets, id)?)?
                .map(Zeroizing::new))
        })
    }

    pub fn group_history(&self, id: Id, ids: &[Id]) -> Result<Vec<(History, HistoryOrigin)>> {
        if ids.len() > 128 {
            return Err(Error::Bound("group page"));
        }
        self.read_groups(|work| {
            ids.iter()
                .map(|event| {
                    let (_, row) = work.application_history(id, *event)?.ok_or(Error::Conflict)?;
                    if row.event.is_hidden() {
                        return Ok((row, HistoryOrigin::Unknown));
                    }
                    // A local original and its request receipt are committed together.
                    // Archive removes the receipt with the exact event. A remote
                    // original can use the same request ID, so compare its event ID too.
                    let request = row.event.header().request;
                    let receipt = work.get(request_key(id, request)?)?;
                    let receipt = receipt.as_deref().map(decode::<RequestReceipt>).transpose()?;
                    let origin = if receipt.is_some_and(|receipt| receipt.id == request && receipt.event == *event) {
                        HistoryOrigin::Own
                    } else {
                        HistoryOrigin::Incoming
                    };
                    Ok((row, origin))
                })
                .collect()
        })
    }

    pub fn group_event(&self, id: Id, event: Id) -> Result<Option<History>> {
        self.read_groups(|work| {
            Ok(work.application_history(id, event)?.map(|(_, row)| row))
        })
    }

    pub fn group_request(
        &self,
        id: Id,
        request: group::RequestId,
    ) -> Result<Option<RequestReceipt>> {
        self.read_groups(|work| {
            work.get(request_key(id, request)?)?
                .as_deref()
                .map(decode)
                .transpose()
        })
    }

    pub fn group_sequence(&self, event: &group::Event) -> Result<Option<Id>> {
        self.group_sequence_at(event.group, event.head, event.member, event.sequence)
    }

    pub fn group_sequence_at(
        &self, group: Id, head: group::Head, member: Id, sequence: u32,
    ) -> Result<Option<Id>> {
        self.read_groups(|work| {
            work.get(sequence_key(group, head, member, sequence)?)?
                .as_deref()
                .map(decode)
                .transpose()
        })
    }

    pub fn group_packet(&self, id: Id, wire_id: Id) -> Result<group::Packet> {
        self.read_groups(|work| {
            work.get(scoped(Namespace::GroupDelivery, id, wire_id)?)?
                .ok_or(Error::Conflict)
                .and_then(|bytes| decode(&bytes))
        })
    }

    pub fn group_transition(&self, id: Id, digest: Id) -> Result<group::Signed<group::Transition>> {
        self.read_groups(|work| work.group_transition_exact(id, digest))
    }
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>>
    Work<'_, N, V>
{
    pub(super) fn group_transition_exact(&mut self, id: Id, digest: Id) -> Result<group::Signed<group::Transition>> {
        self.get(transition_key(id, digest)?)?
            .ok_or(Error::Integrity("missing group transition"))
            .and_then(|bytes| decode(&bytes))
    }
    pub(super) fn application_history(&mut self, group: Id, event: Id) -> Result<Option<(Key, History)>> {
        for kind in [HistoryKind::Text, HistoryKind::File, HistoryKind::Revision, HistoryKind::Reply, HistoryKind::ReplyRevision, HistoryKind::Reaction] {
            if matches!(kind, HistoryKind::Reaction) && !self.root.layout.reactions() { break; }
            if matches!(kind, HistoryKind::Reply | HistoryKind::ReplyRevision) && !self.root.layout.replies() { break; }
            let key = history_key(group, event, kind)?;
            if let Some(raw) = self.get(key)? {
                let row = History::decode(&raw, kind)?;
                if row.event.header().group != group || row.event.id().ok() != Some(event) {
                    return Err(Error::Integrity("group history binding"));
                }
                return Ok(Some((key, row)));
            }
        }
        Ok(None)
    }

    pub(super) fn check_room_request_not_claimed(&mut self, request: group::RequestId) -> Result<()> {
        for id in self.group_ids()?.into_vec() {
            if self.get(request_key(id, request)?)?.is_some() {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }

    pub(super) fn group_ids(&mut self) -> Result<group::Limited<Id, RECORD_LIMIT>> {
        decode(
            &self
                .get_metadata(index_key()?)?
                .ok_or(Error::Integrity("missing group index"))?,
        )
    }

    pub(super) fn group_record(&mut self, id: Id) -> Result<Option<Record>> {
        self.get(key(Namespace::GroupCatalogue, id)?)?
            .map(|bytes| {
                let record = creator::decode_record(&bytes)?;
                if record.id() != id {
                    return Err(Error::Integrity("group record key"));
                }
                record.validate()?;
                Ok(record)
            })
            .transpose()
    }

    fn retired_count(&mut self) -> Result<u32> {
        self.get(retired_count_key()?)?
            .map_or(Ok(0), |bytes| decode(&bytes))
    }

    pub(super) fn group_archive_check(&mut self, operation: Archive) -> Result<()> {
        if !self.group_files_archivable(operation.id, operation.reclaim)? {
            return Err(Error::PolicyRejected("Group archive still owns file copies"));
        }
        let record = self.group_record(operation.id)?.ok_or(Error::Conflict)?;
        if record.head != operation.head || record.revision != operation.revision {
            return Err(Error::StaleGeneration);
        }
        if !record.can_archive()
            || (record.phase == Phase::Retiring) != operation.reclaim
            || self
                .get(key(Namespace::GroupSecrets, operation.id)?)?
                .is_some()
        {
            return Err(Error::PolicyRejected("Group archive has unresolved state"));
        }
        if record.kind()? == kilogram_protocol::channels_v1::Kind::Channel
            && self.channel_state(record.id())?.is_some_and(|state| !state.intents.is_empty())
        {
            return Err(Error::PolicyRejected("Channel publication requires reconciliation"));
        }
        if !operation.reclaim && self.retired_count()? >= RETIRED_LIMIT {
            return Err(Error::Bound("Group retirement replay capacity"));
        }
        Ok(())
    }

    pub(super) fn group_archive_apply(&mut self, operation: Archive) -> Result<()> {
        let mut record = self.group_record(operation.id)?.ok_or(Error::Conflict)?;
        let id = record.id();
        if !operation.reclaim {
            let count = self.retired_count()?.checked_add(1).ok_or(Error::Quota)?;
            self.put(retired_count_key()?, &encode(&count)?, 0, true)?;
            self.put(retired_key(id)?, &encode(&operation.head)?, 0, true)?;
            record.phase = Phase::Retiring;
        } else {
            let events: BTreeSet<_> = record
                .events
                .iter()
                .map(|position| position.event)
                .chain(record.gaps.iter().copied())
                .take(ARCHIVE_BATCH)
                .collect();
            let mut revision_heads = BTreeSet::new();
            for event in &events {
                let (destination, row) = self.application_history(id, *event)?.ok_or(Error::Conflict)?;
                if row.unconfirmed() != 0 {
                    return Err(Error::Integrity("unresolved group archive row"));
                }
                let header = row.event.header();
                let request = request_key(id, header.request)?;
                if let Some(raw) = self.get(request)?
                    && decode::<RequestReceipt>(&raw)?.event == *event
                {
                    self.remove(request)?;
                    self.remove_channel_original(id, header.request)?;
                }
                self.remove(sequence_key(id, header.head, header.member, header.sequence)?)?;
                self.forget_application_original(header, *event)?;
                if self.root.layout.supports_revisions() {
                    self.clear_archived_revision(id, *event)?;
                    revision_heads.insert((header.head.epoch, header.head.id));
                }
                if matches!(&row.event, Application::File(_)) {
                    self.remove_group_file_history(id, *event)?;
                }
                self.remove(destination)?;
            }
            for (epoch, id_at_epoch) in revision_heads {
                self.clear_archived_revision_head(id, group::Head { epoch, id: id_at_epoch }, false)?;
            }
            record
                .events
                .retain(|position| !events.contains(&position.event));
            record.gaps.retain(|event| !events.contains(event));
            let transitions: BTreeSet<_> = record
                .transitions
                .iter()
                .take(ARCHIVE_BATCH)
                .map(|(_, _, digest)| *digest)
                .collect();
            let channel = record.kind()? == kilogram_protocol::channels_v1::Kind::Channel;
            for (head, _, digest) in record.transitions.iter().filter(|row| transitions.contains(&row.2)) {
                self.remove(transition_key(id, *digest)?)?;
                if self.root.layout.supports_revisions() { self.clear_archived_revision_head(id, *head, false)?; }
                if channel {
                    self.remove_channel_epoch(id, *head)?;
                }
            }
            record
                .transitions
                .retain(|(_, _, digest)| !transitions.contains(digest));
            if record.events.is_empty() && record.gaps.is_empty() && record.transitions.is_empty() {
                if self.root.layout.supports_revisions() {
                    self.clear_archived_revision_head(id, record.head, false)?;
                    self.clear_archived_revision_head(id, record.head, true)?;
                }
                self.remove_group_file_epoch(id)?;
                if channel {
                    self.remove_channel_epoch(id, record.head)?;
                    if let Some(close) = &record.closure {
                        self.remove_channel_epoch(id, close.data.parent)?;
                    }
                    self.remove_channel_state(id)?;
                }
                let originals = legacy_originals_key(id)?;
                if self.get(originals)?.is_some() {
                    self.remove(originals)?;
                }
                let mut ids = self.group_ids()?;
                ids.retain(|entry| *entry != id);
                self.put(index_key()?, &encode(&ids)?, 0, true)?;
                self.reading_release_room(&record)?;
                self.retire_notification_mute(id, channel)?;
                return self.remove(key(Namespace::GroupCatalogue, id)?);
            }
        }
        record.revision = record
            .revision
            .checked_add(1)
            .ok_or(Error::Bound("group revision"))?;
        self.put(
            key(Namespace::GroupCatalogue, id)?,
            &creator::encode_record(&record)?,
            0,
            true,
        )
    }

    pub(super) fn group_initialize(&mut self, upgrade: GroupsUpgrade) -> Result<()> {
        self.root
            .contacts
            .as_mut()
            .ok_or(Error::UnsupportedRuntimeProfile)?
            .group_upgrade = Some(upgrade);
        self.root.layout = RootLayout::RuntimeGroups10;
        self.put(index_key()?, &encode(&Vec::<Id>::new())?, 0, true)
    }

    pub(super) fn preserve_legacy_group_originals(&mut self) -> Result<()> {
        for id in self.group_ids()?.into_vec() {
            let record = self.group_record(id)?.ok_or(Error::Integrity("missing group"))?;
            let mut originals = BTreeSet::new();
            let active_positions = record.events.iter().filter(|position| position.epoch == record.head.epoch)
                .map(|position| position.event).chain(record.gaps.iter().copied());
            for event in active_positions {
                let (_, history) = self.application_history(id, event)?.ok_or(Error::Integrity("missing group history"))?;
                let header = history.event.header();
                if header.head == record.head {
                    originals.insert(application_original(header));
                }
            }
            if !originals.is_empty() {
                let originals = group::Limited::new(originals.into_iter().collect())
                    .map_err(|_| Error::Bound("legacy group originals"))?;
                let retained = LegacyOriginals { head: record.head, originals };
                self.put(legacy_originals_key(id)?, &encode(&retained)?, 0, true)?;
            }
        }
        Ok(())
    }

    fn track_application_original(&mut self, row: &History, event: Id) -> Result<()> {
        if !self.root.layout.supports_group_files() {
            return Ok(());
        }
        let header = row.event.header();
        let key = application_original_key(header)?;
        if let Some(raw) = self.get(key)? {
            if decode::<Id>(&raw)? != event {
                return Err(Error::Conflict);
            }
            return Ok(());
        }
        if matches!(&row.event, Application::File(_))
            && let Some(raw) = self.get(legacy_originals_key(header.group)?)?
        {
            let legacy: LegacyOriginals = decode(&raw)?;
            if legacy.head == header.head && legacy.originals.binary_search(&application_original(header)).is_ok() {
                return Err(Error::Conflict);
            }
        }
        self.put(key, &encode(&event)?, 0, true)
    }

    fn forget_application_original(&mut self, header: EventHeader<'_>, event: Id) -> Result<()> {
        let key = application_original_key(header)?;
        if self.root.layout.supports_group_files()
            && let Some(raw) = self.get(key)?
            && decode::<Id>(&raw)? == event
        {
            self.remove(key)?;
        }
        Ok(())
    }

    pub(super) fn group_check(&mut self, operation: &Apply) -> Result<()> {
        self.group_check_with_creator_replacement(operation, false)
    }

    fn group_check_with_creator_replacement(&mut self, operation: &Apply, replacement: bool) -> Result<()> {
        let authority = if replacement { RoomMutation::RecoveryReplacement } else { RoomMutation::Ordinary };
        self.group_check_with_authority(operation, authority)
    }

    fn group_check_with_authority(&mut self, operation: &Apply, authority: RoomMutation) -> Result<()> {
        if !self.root.layout.supports_groups() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let replacement = authority != RoomMutation::Ordinary;
        let record = &operation.record;
        if !self.root.layout.supports_group_files() && operation.history.iter()
            .any(|row| matches!(&row.event, Application::File(_)))
        {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        record.validate()?;
        let prior = self.group_record(record.id())?;
        if authority != RoomMutation::LegacyConversion {
            if self.root.layout == RootLayout::RuntimeRecovery20
                && (self.read_legacy_conversion(record.id())?.is_some() || self.read_legacy_conversion_vote(record.id())?.is_some())
            {
                return Err(Error::PolicyRejected("approved room conversion needs reconciliation"));
            }
            if let Some(old) = &prior
                && old.current_scoped()? != record.current_scoped()?
            {
                return Err(Error::PolicyRejected("room mode requires exact conversion"));
            }
        }
        if !replacement && self.root.layout == RootLayout::RuntimeRecovery20
            && let Some(previous) = &prior
            && previous.phase == Phase::Active && record.phase == Phase::Active && record.head != previous.head
            && self.lost_member_issuer_stage(record.id())?.is_some_and(|stage| stage.staged.issuer_stage.data.parent == previous.head)
        {
            return Err(Error::PolicyRejected("room member return is staged"));
        }
        if !replacement && matches!(&operation.secrets, SecretChange::Replace(_))
            && let Some(previous) = &prior
            && previous.phase == Phase::Active && record.phase == Phase::Active
            && record.head == previous.head && self.room_provider_fenced(record.id(), previous.head)?
        {
            return Err(Error::PolicyRejected("room replacement already staged"));
        }
        if !replacement && prior.as_ref().map(|old| &old.creator_history)
            .unwrap_or(&CreatorHistory::default()) != &record.creator_history
        {
            return Err(Error::PolicyRejected("effective creator requires room recovery authorization"));
        }
        if record.phase == Phase::Retiring
            || prior
                .as_ref()
                .is_some_and(|old| old.phase == Phase::Retiring)
            || (prior.is_none() && self.get(retired_key(record.id())?)?.is_some())
            || record.unconfirmed != prior.as_ref().map_or(0, |old| old.unconfirmed)
        {
            return Err(Error::Conflict);
        }
        if prior.as_ref().map(|old| old.revision) != operation.before
            || record.revision
                != operation
                    .before
                    .unwrap_or(0)
                    .checked_add(1)
                    .ok_or(Error::Bound("group revision"))?
            || prior.as_ref().is_some_and(|old| {
                old.origin != record.origin || old.head.epoch > record.head.epoch
            })
        {
            return Err(Error::StaleGeneration);
        }
        if let SecretChange::Replace(bytes) = &operation.secrets
            && (bytes.is_empty() || bytes.len() > group::SNAPSHOT_LIMIT)
        {
            return Err(Error::Bound("MLS provider snapshot"));
        }
        if matches!(record.phase, Phase::Left | Phase::Removed | Phase::Closed) {
            let scoped = self.root.layout.scoped()
                && record.current_scoped()?;
            let recovered = self.root.layout == RootLayout::RuntimeRecovery20;
            let terminal_identity = |bytes: &[u8]| scoped
                && (bytes.starts_with(group::scoped::TERMINAL_IDENTITY_PREFIX)
                    || recovered
                        && bytes.starts_with(group::scoped::RECOVERED_TERMINAL_IDENTITY_PREFIX));
            match operation.secrets {
                SecretChange::Remove => (),
                SecretChange::Keep if self.get(key(Namespace::GroupSecrets, record.id())?)?
                    .is_none_or(|bytes| terminal_identity(bytes.as_ref())) => (),
                SecretChange::Replace(ref bytes) if terminal_identity(bytes) => (),
                _ => return Err(Error::Integrity("inactive group secrets")),
            }
        }
        if operation.history.len() > 16
            || operation.abandoned.len() > GAP_LIMIT
            || operation.delivery.len() > DEBT_LIMIT
            || operation.enqueue.len() > 16
            || operation.discard.len() > DEBT_LIMIT
        {
            return Err(Error::Bound("group changed row count"));
        }
        let index = self.group_ids()?;
        use kilogram_protocol::channels_v1::Kind;
        let kind = record.kind()?;
        if kind == Kind::Channel && !self.root.layout.supports_channels() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let is_active = |phase| matches!(phase, Phase::Active | Phase::Joining);
        let adding_active = is_active(record.phase) && prior.as_ref().is_none_or(|old| !is_active(old.phase));
        let mut reserved_rooms = 0;
        let mut reserved_channels = 0;
        if self.root.layout == RootLayout::RuntimeRecovery20 && (prior.is_none() || adding_active)
            && let Some(metadata) = self.recovered_metadata()?
            && let Some(catalogue) = metadata.catalogue()
        {
            for room in catalogue.rooms().iter().filter(|room| {
                catalogue.prepared_rooms().iter().any(|prepared| prepared.room() == room.room)
            }) {
                if index.contains(&room.room) || self.get(retired_key(room.room)?)?.is_some() {
                    continue;
                }
                if room.room == record.id() {
                    if !replacement {
                        return Err(Error::PolicyRejected("room slot is reserved for recovery"));
                    }
                    continue;
                }
                reserved_rooms += 1;
                reserved_channels += usize::from(room.channel);
            }
        }
        if prior.is_none() && index.len() + reserved_rooms >= RECORD_LIMIT {
            return Err(Error::Quota);
        }
        let mut active = usize::from(is_active(record.phase));
        let mut active_channels = active * usize::from(kind == Kind::Channel);
        for id in index.iter().filter(|id| **id != record.id()) {
            if let Some(old) = self.group_record(*id)?
                && is_active(old.phase)
            {
                active += 1;
                active_channels += usize::from(old.kind()? == Kind::Channel);
            }
        }
        if active + reserved_rooms > ACTIVE_LIMIT || active_channels + reserved_channels > 1 {
            return Err(Error::Quota);
        }
        if kind == Kind::Channel {
            let publisher = record.roster.iter()
                .find(|leaf| leaf.data.peer == record.creator());
            for row in &operation.history {
                let author = record.creator_at(row.event.header().head);
                let signature = match &row.event {
                    Application::Reaction(_) => return Err(Error::Conflict),
                    Application::Text(event) => event.verify(author.device,
                        kilogram_protocol::channels_v1::PUBLICATION, group::MAX_APPLICATION),
                    Application::File(event) => files::FileEvent::verify_channel_author(
                        event, author),
                    Application::Revision(event) => event.verify(
                        author.device, kilogram_protocol::revisions_v1::CHANNEL_EVENT,
                        group::MAX_APPLICATION,
                    ),
                    Application::Reply(event) => event.verify(
                        author.device, kilogram_protocol::replies_v1::CHANNEL_EVENT,
                        group::MAX_APPLICATION,
                    ),
                    Application::ReplyRevision(event) => event.verify(
                        author.device, kilogram_protocol::replies_v1::CHANNEL_REVISION,
                        group::MAX_APPLICATION,
                    ),
                };
                let already_stored = self.application_history(record.id(), row.event.id()
                    .map_err(|_| Error::Integrity("channel event ID"))?)?.is_some();
                if signature.is_err() || !already_stored
                    && !publisher.is_some_and(|leaf| leaf.data.id == row.event.header().member)
                {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(())
    }

    pub(super) fn group_apply(&mut self, mut operation: Apply) -> Result<()> {
        let id = operation.record.id();
        let mut reading_points = Vec::new();
        if operation.before.is_none() {
            let mut ids = self.group_ids()?.into_vec();
            ids.push(id);
            self.put(index_key()?, &encode(&ids)?, 0, true)?;
        }
        let secret = key(Namespace::GroupSecrets, id)?;
        match &operation.secrets {
            SecretChange::Keep => (),
            SecretChange::Replace(bytes) => self.put(secret, bytes, 0, true)?,
            SecretChange::Remove => {
                if self.get(secret)?.is_some() {
                    self.remove(secret)?;
                }
            }
        }
        for event in &operation.history {
            let header = event.event.header();
            if header.group != id
                || matches!(&event.event, Application::Text(text) if text.data.text.len() > group::MAX_TEXT)
            {
                return Err(Error::Bound("group event"));
            }
            let event_id = event.event.id().map_err(|_| Error::Bound("group event ID"))?;
            if matches!(&event.event, Application::Reply(_) | Application::ReplyRevision(_)) && !self.root.layout.replies() {
                return Err(Error::UnsupportedRuntimeProfile);
            }
            if let Application::Reaction(reaction) = &event.event {
                if !self.root.layout.reactions()
                    || operation.record.kind()? != kilogram_protocol::channels_v1::Kind::Group {
                    return Err(Error::UnsupportedRuntimeProfile);
                }
                let record = &operation.record;
                let leaf = record.roster.iter().find(|leaf| leaf.data.id == header.member)
                    .ok_or(Error::Conflict)?;
                if header.head != record.head || reaction.verify(leaf.data.peer.device,
                    kilogram_protocol::reactions_v1::GROUP_EVENT, kilogram_protocol::reactions_v1::MAX_APPLICATION).is_err()
                {
                    return Err(Error::Conflict);
                }
                let tag = self.group_revision_tag(record)?;
                let prior = self.application_history(id, event_id)?;
                if !event.waiting && prior.as_ref().is_none_or(|(_, row)| row.waiting) {
                    let domain = super::reactions::room_domain(record, &tag)?;
                    let actor = super::reactions::room_actor(leaf)?;
                    let valid = self.check_room_reaction_target(record, &tag, reaction.data.body.intent)?;
                    let local = operation.request.as_ref().is_some_and(|request| request.event == event_id);
                    if local {
                        let desired = self.reaction_outcome(header.request)?.ok_or(Error::Conflict)?;
                        if desired.state != super::reactions::RequestState::Desired
                            || desired.command.slot.actor != actor || desired.command.slot.domain != domain
                            || desired.command.intent != reaction.data.body.intent || !valid {
                            return Err(Error::Conflict);
                        }
                    }
                    let slot = super::reactions::OwnSlot { domain, actor, target: reaction.data.body.intent.target };
                    let before = self.has_reaction_selection(slot)?;
                    let effect = self.apply_reaction(domain, actor, Some(header.head), header.request, event_id, reaction.data.body, valid)?;
                    if effect == kilogram_protocol::reactions_v1::Effect::Applied {
                        self.update_group_clear_reserve(record, before, reaction.data.body.intent.choice.is_some())?;
                    }
                    if local {
                        use super::reactions::RequestState;
                        let state = if event.unconfirmed() == 0 {
                            RequestState::Delivered(event_id)
                        } else {
                            RequestState::Materialized(event_id)
                        };
                        self.set_reaction_request_state(header.request, state)?;
                    }
                }
            }
            if let Application::Reply(reply) = &event.event {
                reply.data.text.value().map_err(|_| Error::Bound("group reply body"))?;
                if !matches!(reply.data.text.target.scope, kilogram_protocol::replies_v1::Scope::Room { .. })
                    || reply.data.text.target.event == event_id
                {
                    return Err(Error::Conflict);
                }
            }
            self.track_application_original(event, event_id)?;
            let position = Position {
                epoch: header.head.epoch,
                height: event.height,
                event: event_id,
            };
            if if event.waiting {
                event.height != 0 || !operation.record.gaps.contains(&event_id)
            } else {
                operation.record.events.binary_search(&position).is_err()
            } {
                return Err(Error::Conflict);
            }
            let destination = history_key(id, event_id, event.event.kind())?;
            let previous = self.application_history(id, event_id)?;
            if self.root.layout.reading() && !event.waiting
                && !event.event.is_hidden()
                && previous.as_ref().is_none_or(|(_, row)| row.waiting)
                && !operation.request.as_ref().is_some_and(|request| request.event == event_id)
            {
                reading_points.push(position);
            }
            if self.root.layout.supports_revisions() && previous.is_none()
                && header.head == operation.record.head
                && !matches!(event.event, Application::File(_))
            {
                let tag = self.group_revision_tag(&operation.record)?;
                self.keep_revision_roster(id, header.head, &tag)?;
            }
            if let Application::Revision(revision) | Application::ReplyRevision(revision) = &event.event
                && previous.as_ref().is_none_or(|(_, row)| row.waiting)
            {
                let location = super::revisions::Location::Group(id);
                let stream = if operation.record.kind()? == kilogram_protocol::channels_v1::Kind::Channel {
                    [0; 32]
                } else {
                    header.head.id
                };
                self.require_revisions(location, stream)?;
                if !event.waiting {
                    let local = operation.request.as_ref().is_some_and(|request| request.event == event_id);
                    let reply_revision = matches!(event.event, Application::ReplyRevision(_));
                    let outcome = self.apply_group_revision_kind(&operation.record, revision, event_id, local, reply_revision)?;
                    self.remember_revision_outcome(location, event_id, outcome)?;
                }
            }
            if let Some((existing, previous)) = previous {
                if existing != destination || previous.event != event.event {
                    return Err(Error::Conflict);
                }
                operation.record.unconfirmed = operation
                    .record
                    .unconfirmed
                    .checked_sub(previous.unconfirmed())
                    .ok_or(Error::Integrity("group delivery count underflow"))?;
            }
            operation.record.unconfirmed = operation
                .record
                .unconfirmed
                .checked_add(event.unconfirmed())
                .ok_or(Error::Bound("group delivery count"))?;
            let sequence = sequence_key(id, header.head, header.member, header.sequence)?;
            if let Some(raw) = self.get(sequence)? {
                if decode::<Id>(&raw)? != event_id {
                    return Err(Error::Conflict);
                }
            } else {
                self.put(sequence, &encode(&event_id)?, 0, true)?;
            }
            self.put(destination, &encode(event)?, 0, true)?;
        }
        for event in operation.abandoned {
            let (destination, mut previous) = self.application_history(id, event)?.ok_or(Error::Conflict)?;
            let header = previous.event.header();
            if !previous.waiting
                || operation.record.gaps.contains(&event)
                || header.head == operation.record.head
            {
                return Err(Error::Conflict);
            }
            if previous.event.is_revision() {
                self.remember_revision_outcome(super::revisions::Location::Group(id), event,
                    super::revisions::Outcome::Inapplicable)?;
                // The old OpenMLS epoch cannot unlock this dependency. Keep
                // its already authenticated source in the reserved history
                // position, with a terminal outcome instead of a visible row.
                let audit = Position { epoch: header.head.epoch, height: 0, event };
                let position = operation.record.events.binary_search(&audit).err().ok_or(Error::Conflict)?;
                operation.record.events.insert(position, audit).map_err(|_| Error::Quota)?;
                previous.waiting = false;
                self.put(destination, &encode(&previous)?, 0, true)?;
                continue;
            }
            self.remove(sequence_key(id, header.head, header.member, header.sequence)?)?;
            self.forget_application_original(header, event)?;
            if matches!(&previous.event, Application::File(_)) {
                self.remove_group_file_history(id, event)?;
            }
            self.remove(destination)?;
            operation.record.unconfirmed = operation
                .record
                .unconfirmed
                .checked_sub(previous.unconfirmed())
                .ok_or(Error::Integrity("group delivery count underflow"))?;
        }
        if self.root.layout.supports_revisions() {
            self.reconcile_group_revision_dependencies(&operation.record)?;
        }
        if let Some(request) = operation.request {
            let row = operation.history.iter().find(|row| {
                let header = row.event.header();
                header.request == request.id
                    && row.event.id().ok() == Some(request.event)
                    && operation
                        .record
                        .local
                        .as_ref()
                        .is_some_and(|own| own.data.id == header.member)
            });
            let destination = request_key(id, request.id)?;
            if row.is_none() || self.get(destination)?.is_some() {
                return Err(Error::Conflict);
            }
            if self.root.layout.reactions()
                && !row.is_some_and(|row| matches!(&row.event, Application::Reaction(_)))
                && self.reaction_outcome(request.id)?.is_some()
            {
                return Err(Error::Conflict);
            }
            self.put(destination, &encode(&request)?, 0, true)?;
        }
        if self.root.layout.reactions() && operation.record.kind()? == kilogram_protocol::channels_v1::Kind::Group
            && operation.record.events.len() + operation.record.gaps.len()
                + usize::from(self.group_clear_count(&operation.record)?) > HISTORY_LIMIT
        {
            return Err(Error::Quota);
        }
        self.reading_arrivals_room(&operation.record, operation.before.is_none(), reading_points)?;
        for update in operation.delivery {
            let (destination, mut row) =
                self.application_history(id, update.event)?.ok_or(Error::Conflict)?;
            let before = row.unconfirmed();
            let (_, state) = row
                .deliveries
                .iter_mut()
                .find(|(peer, _)| *peer == update.target)
                .ok_or(Error::Conflict)?;
            if matches!(&row.event, Application::Reaction(_))
                || operation.record.kind()? == kilogram_protocol::channels_v1::Kind::Channel
                || !(*state == group::Delivery::Unknown
                && matches!(
                    update.result,
                    group::Delivery::EpochChanged | group::Delivery::Expired
                ))
            {
                *state = update.result;
            }
            operation.record.unconfirmed = operation
                .record
                .unconfirmed
                .checked_sub(before)
                .ok_or(Error::Integrity("group delivery count underflow"))?
                .checked_add(row.unconfirmed())
                .ok_or(Error::Bound("group delivery count"))?;
            if let Some(effect) = update.effect {
                if update.result != group::Delivery::Stored || !matches!(&row.event, Application::Reaction(_)) {
                    return Err(Error::Conflict);
                }
                self.save_peer_reaction_effect(row.event.header().request, update.event, update.target.device, effect)?;
            }
            if matches!(&row.event, Application::Reaction(_)) && row.deliveries.iter().all(|(_, result)| {
                matches!(result, group::Delivery::Stored | group::Delivery::EpochChanged | group::Delivery::Expired)
            }) {
                let header = row.event.header();
                let terminal = if row.deliveries.iter().all(|(_, result)| *result == group::Delivery::Stored) {
                    super::reactions::RequestState::Delivered(update.event)
                } else {
                    super::reactions::RequestState::RetiredOriginal(update.event)
                };
                if self.reaction_outcome(header.request)?.is_some() {
                    self.set_reaction_request_state(header.request, terminal)?;
                }
            }
            self.put(destination, &encode(&row)?, 0, true)?;
        }
        for packet in &operation.enqueue {
            let wire_id = group::frame_id(packet).map_err(|_| Error::Bound("group frame ID"))?;
            if packet.data.group != id
                || !operation
                    .record
                    .debts
                    .iter()
                    .any(|debt| debt.wire_id == wire_id)
            {
                return Err(Error::Conflict);
            }
            self.put(
                scoped(Namespace::GroupDelivery, id, wire_id)?,
                &encode(packet)?,
                0,
                true,
            )?;
        }
        for wire_id in operation.discard {
            if operation
                .record
                .debts
                .iter()
                .any(|debt| debt.wire_id == wire_id)
            {
                return Err(Error::Conflict);
            }
            let stored = scoped(Namespace::GroupDelivery, id, wire_id)?;
            if self.get(stored)?.is_some() {
                self.remove(stored)?;
            }
        }
        if let Some(transition) = operation.retain_transition {
            let bytes = encode(&transition)?;
            let digest = group::digest(b"commit-object", &bytes);
            if transition.data.group != id
                || !operation.record.transitions.contains(&(
                    transition.data.parent,
                    transition.data.head,
                    digest,
                ))
            {
                return Err(Error::Conflict);
            }
            self.put(transition_key(id, digest)?, &bytes, 0, true)?;
        }
        if let Some(digest) = operation.retire_transition {
            if operation
                .record
                .transitions
                .iter()
                .any(|entry| entry.2 == digest)
            {
                return Err(Error::Conflict);
            }
            if self.root.layout.supports_revisions() {
                let parent = self.group_transition_exact(id, digest)?.data.parent;
                if !operation.record.events.iter().any(|entry| entry.epoch == parent.epoch) {
                    self.clear_archived_revision_head(id, parent, false)?;
                }
            }
            self.remove(transition_key(id, digest)?)?;
        }
        self.put(
            key(Namespace::GroupCatalogue, id)?,
            &creator::encode_record(&operation.record)?,
            0,
            true,
        )
    }
}
