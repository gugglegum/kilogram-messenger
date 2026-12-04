//! Group records share the authenticated Vault and its one writer.
use super::{contacts_root::ACCOUNT_OWNER, *};
use kilogram_protocol::groups_v1 as group;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use zeroize::Zeroize;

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
pub struct Record {
    pub genesis: group::Signed<group::Genesis>,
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

impl Record {
    pub fn id(&self) -> Id {
        self.genesis.data.group
    }

    pub fn can_archive(&self) -> bool {
        matches!(self.phase, Phase::Removed | Phase::Closed | Phase::Retiring)
            && self.pending.is_none()
            && self.debts.is_empty()
            && self.unconfirmed == 0
    }

    fn validate(&self) -> Result<()> {
        let group = self.id();
        let title = &self.genesis.data.title;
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
                .is_some_and(|p| p.offer.data.genesis != self.genesis)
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
                    .any(|member| member.data.peer == self.genesis.data.creator))
        {
            return Err(Error::Integrity("active group roster"));
        }
        self.genesis
            .verify(self.genesis.data.creator.device, group::GENESIS, 1024)
            .map_err(|_| Error::Integrity("group genesis"))?;
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct History {
    pub event: group::Signed<group::Event>,
    pub height: u32,
    pub waiting: bool,
    pub deliveries: group::Limited<(group::Peer, group::Delivery), { group::MEMBERS }>,
}
impl History {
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

fn index_key() -> Result<Key> {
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

fn sequence_key(event: &group::Event) -> Result<Key> {
    let mut scope = Vec::with_capacity(32 + 32 + 4);
    scope.extend_from_slice(&event.head.id);
    scope.extend_from_slice(&event.member);
    scope.extend_from_slice(&event.sequence.to_be_bytes());
    scoped(
        Namespace::GroupHistory,
        event.group,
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

    fn read_groups<T>(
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
        if self.store.root.layout != RootLayout::RuntimeGroups10 {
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

    pub fn group_history(&self, id: Id, ids: &[Id]) -> Result<Vec<History>> {
        if ids.len() > 128 {
            return Err(Error::Bound("group page"));
        }
        self.read_groups(|work| {
            ids.iter()
                .map(|event| {
                    work.get(scoped(Namespace::GroupHistory, id, *event)?)?
                        .ok_or(Error::Conflict)
                        .and_then(|bytes| decode(&bytes))
                })
                .collect()
        })
    }

    pub fn group_event(&self, id: Id, event: Id) -> Result<Option<History>> {
        self.read_groups(|work| {
            work.get(scoped(Namespace::GroupHistory, id, event)?)?
                .map(|bytes| decode(&bytes))
                .transpose()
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
        self.read_groups(|work| {
            work.get(sequence_key(event)?)?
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
        self.read_groups(|work| {
            work.get(transition_key(id, digest)?)?
                .ok_or(Error::Integrity("missing group transition"))
                .and_then(|bytes| decode(&bytes))
        })
    }
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>>
    Work<'_, N, V>
{
    fn group_ids(&mut self) -> Result<group::Limited<Id, RECORD_LIMIT>> {
        decode(
            &self
                .get(index_key()?)?
                .ok_or(Error::Integrity("missing group index"))?,
        )
    }

    fn group_record(&mut self, id: Id) -> Result<Option<Record>> {
        self.get(key(Namespace::GroupCatalogue, id)?)?
            .map(|bytes| {
                let record: Record = decode(&bytes)?;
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
            for event in &events {
                let destination = scoped(Namespace::GroupHistory, id, *event)?;
                let row: History = decode(&self.get(destination)?.ok_or(Error::Conflict)?)?;
                if row.unconfirmed() != 0 {
                    return Err(Error::Integrity("unresolved group archive row"));
                }
                let request = request_key(id, row.event.data.request)?;
                if let Some(raw) = self.get(request)?
                    && decode::<RequestReceipt>(&raw)?.event == *event
                {
                    self.remove(request)?;
                }
                self.remove(sequence_key(&row.event.data)?)?;
                self.remove(destination)?;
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
            for digest in &transitions {
                self.remove(transition_key(id, *digest)?)?;
            }
            record
                .transitions
                .retain(|(_, _, digest)| !transitions.contains(digest));
            if record.events.is_empty() && record.gaps.is_empty() && record.transitions.is_empty() {
                let mut ids = self.group_ids()?;
                ids.retain(|entry| *entry != id);
                self.put(index_key()?, &encode(&ids)?, 0, true)?;
                return self.remove(key(Namespace::GroupCatalogue, id)?);
            }
        }
        record.revision = record
            .revision
            .checked_add(1)
            .ok_or(Error::Bound("group revision"))?;
        self.put(
            key(Namespace::GroupCatalogue, id)?,
            &encode(&record)?,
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

    pub(super) fn group_check(&mut self, operation: &Apply) -> Result<()> {
        if self.root.layout != RootLayout::RuntimeGroups10 {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let record = &operation.record;
        record.validate()?;
        let prior = self.group_record(record.id())?;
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
                old.genesis != record.genesis || old.head.epoch > record.head.epoch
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
            match operation.secrets {
                SecretChange::Remove => (),
                SecretChange::Keep
                    if self
                        .get(key(Namespace::GroupSecrets, record.id())?)?
                        .is_none() =>
                {
                    ()
                }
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
        if prior.is_none() && index.len() >= RECORD_LIMIT {
            return Err(Error::Quota);
        }
        let mut active = usize::from(matches!(record.phase, Phase::Active | Phase::Joining));
        for id in index.iter().filter(|id| **id != record.id()) {
            if self
                .group_record(*id)?
                .is_some_and(|old| matches!(old.phase, Phase::Active | Phase::Joining))
            {
                active += 1;
            }
        }
        if active > ACTIVE_LIMIT {
            return Err(Error::Quota);
        }
        Ok(())
    }

    pub(super) fn group_apply(&mut self, mut operation: Apply) -> Result<()> {
        let id = operation.record.id();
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
            if event.event.data.group != id || event.event.data.text.len() > group::MAX_TEXT {
                return Err(Error::Bound("group event"));
            }
            let event_id =
                group::event_id(&event.event).map_err(|_| Error::Bound("group event ID"))?;
            let position = Position {
                epoch: event.event.data.head.epoch,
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
            let destination = scoped(Namespace::GroupHistory, id, event_id)?;
            if let Some(raw) = self.get(destination)? {
                let previous: History = decode(&raw)?;
                if previous.event != event.event {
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
            let sequence = sequence_key(&event.event.data)?;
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
            let destination = scoped(Namespace::GroupHistory, id, event)?;
            let previous: History = decode(&self.get(destination)?.ok_or(Error::Conflict)?)?;
            if !previous.waiting
                || operation.record.gaps.contains(&event)
                || previous.event.data.head == operation.record.head
            {
                return Err(Error::Conflict);
            }
            self.remove(sequence_key(&previous.event.data)?)?;
            self.remove(destination)?;
            operation.record.unconfirmed = operation
                .record
                .unconfirmed
                .checked_sub(previous.unconfirmed())
                .ok_or(Error::Integrity("group delivery count underflow"))?;
        }
        if let Some(request) = operation.request {
            let row = operation.history.iter().find(|row| {
                row.event.data.request == request.id
                    && group::event_id(&row.event).ok() == Some(request.event)
                    && operation
                        .record
                        .local
                        .as_ref()
                        .is_some_and(|own| own.data.id == row.event.data.member)
            });
            let destination = request_key(id, request.id)?;
            if row.is_none() || self.get(destination)?.is_some() {
                return Err(Error::Conflict);
            }
            self.put(destination, &encode(&request)?, 0, true)?;
        }
        for update in operation.delivery {
            let destination = scoped(Namespace::GroupHistory, id, update.event)?;
            let mut row: History = decode(&self.get(destination)?.ok_or(Error::Conflict)?)?;
            let before = row.unconfirmed();
            let (_, state) = row
                .deliveries
                .iter_mut()
                .find(|(peer, _)| *peer == update.target)
                .ok_or(Error::Conflict)?;
            if !(*state == group::Delivery::Unknown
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
            self.remove(transition_key(id, digest)?)?;
        }
        self.put(
            key(Namespace::GroupCatalogue, id)?,
            &encode(&operation.record)?,
            0,
            true,
        )
    }
}
