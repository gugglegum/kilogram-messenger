//! Authenticated reaction effects in the account's existing encrypted tree.
use super::*;
mod clear_queue;
mod retention;
use kilogram_protocol::{
    group_files_v1::LeafIdentity,
    groups_v1::{self as group, Head, Limited, RequestId},
    reactions_v1::{Body, ChannelEvent, Choice, Effect, Intent, Receipt},
    replies_v1::Reference,
};
use serde::{Deserialize, Serialize};

const ACTIVE_LIMIT: u32 = 4096;
const RETAINED_OUTCOMES: usize = 128;
const MAX_VALUE_BYTES: usize = 8 * 1024;
const MAX_DESIRED: usize = 32;
const METADATA_LIMIT: u64 = 2 * 1024 * 1024;
const METADATA_RESERVE: u64 = 128 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Domain {
    Direct {
        context: Id,
        dialog: Id,
        epoch: Id,
        certificates: [Id; 2],
    },
    Group {
        room: Id,
        head: Head,
        audience: Id,
    },
    Channel {
        room: Id,
        audience: Id,
    },
}

impl Domain {
    fn id(self) -> Result<Id> {
        digest(b"kg:vault:reaction-domain/v1", &self)
    }

    pub fn audience(self) -> Result<Id> {
        match self {
            Self::Direct { certificates, .. } => {
                digest(b"kg:reaction:direct-audience/v1", &certificates)
            }
            Self::Group { audience, .. } | Self::Channel { audience, .. } => Ok(audience),
        }
    }

    fn room(self) -> Option<Id> {
        match self {
            Self::Group { room, .. } | Self::Channel { room, .. } => Some(room),
            Self::Direct { .. } => None,
        }
    }
}

pub(super) fn direct_domain(spec: &RuntimeContextSpec, head: &RuntimeHead) -> Result<Domain> {
    let (dialog, epoch) = head
        .dialog
        .zip(head.epoch)
        .ok_or(Error::HistoryUnavailable)?;
    Ok(Domain::Direct {
        context: head.context,
        dialog,
        epoch,
        certificates: spec.certs,
    })
}

pub fn room_domain(record: &groups::Record, tag: &revisions::RosterTag) -> Result<Domain> {
    let audience = digest(b"kg:reaction:room-audience/v1", &tag.audience)?;
    let room = record.id();
    if record.kind()? == kilogram_protocol::channels_v1::Kind::Channel {
        Ok(Domain::Channel { room, audience })
    } else {
        Ok(Domain::Group {
            room,
            head: record.head,
            audience,
        })
    }
}

pub fn room_actor(leaf: &group::Signed<group::Leaf>) -> Result<Id> {
    Ok(LeafIdentity::from_leaf(leaf)
        .map_err(|_| Error::Conflict)?
        .incarnation)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OwnSlot {
    pub domain: Domain,
    pub actor: Id,
    pub target: Reference,
}

impl OwnSlot {
    fn id(self) -> Result<Id> {
        digest(b"kg:vault:reaction-slot/v1", &self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetDesired {
    pub slot: OwnSlot,
    pub request: RequestId,
    pub expected: u64,
    pub intent: Intent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum RequestState {
    Desired,
    Superseded,
    Queued,
    Materialized(Id),
    Delivered(Id),
    RetiredOriginal(Id),
    Retired,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RequestOutcome {
    pub command: SetDesired,
    pub revision: u64,
    pub state: RequestState,
    pub effects: [Option<PeerEffect>; 4],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PeerEffect {
    pub peer: Id,
    pub effect: Effect,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct DirectResult {
    pub domain: Domain,
    pub request: RequestId,
    pub event: Id,
    pub peer: Id,
    pub effect: Option<Effect>,
}

type StatusPending = Limited<(RequestId, Id), 16>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ObservedEffect {
    pub domain: Domain,
    pub actor: Id,
    pub request: RequestId,
    pub event: Id,
    pub effect: Effect,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct Summary {
    pub totals: [u8; 5],
    pub own: Option<Choice>,
    pub delivery: Option<RequestState>,
    pub can_choose: bool,
    pub private: bool,
    pub confirmed: u8,
    pub not_applied: u8,
}

#[derive(Default, Deserialize, Serialize)]
struct Pending {
    slots: Limited<PendingSlot, MAX_DESIRED>,
}

#[derive(Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
struct PendingSlot {
    slot: Id,
    domain: Id,
    room: Option<Id>,
}

impl PendingSlot {
    fn for_slot(slot: OwnSlot) -> Result<Self> {
        Ok(Self {
            slot: slot.id()?,
            domain: slot.domain.id()?,
            room: slot.domain.room(),
        })
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Receipts {
    local: Limited<RequestId, RETAINED_OUTCOMES>,
    peer: Limited<Id, RETAINED_OUTCOMES>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Outstanding {
    request: RequestId,
    clear: bool,
}

type OutstandingList = Limited<Outstanding, 5>;

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Watermark {
    step: u64,
    event: Id,
    head: Option<Head>,
    admissible: bool,
    conflict: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Selection {
    actor: Id,
    choice: Choice,
}

type Selections = Limited<Selection, 4>;

#[derive(Clone, Copy, Deserialize, Serialize)]
struct ClearReserve {
    head: Head,
    count: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct ChannelPending {
    pub head: Head,
    pub domain: Domain,
    pub wire_id: Id,
    pub event: Id,
    pub request: RequestId,
    pub publisher: group::Peer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct ChannelReceipt {
    pub head: Head,
    pub domain: Domain,
    pub actor: Id,
    pub step: u64,
    pub receipt: Receipt,
}

#[derive(Clone, Serialize)]
pub enum ChannelChange {
    Enqueue {
        event: group::Signed<ChannelEvent>,
        wire_id: Id,
    },
    Receive {
        event: group::Signed<ChannelEvent>,
        wire_id: Id,
    },
    Acknowledge {
        head: Head,
        receipt: Receipt,
    },
}

#[derive(Default, Deserialize, Serialize)]
struct ChannelState {
    pending: Option<ChannelPending>,
    previous: Option<ChannelPending>,
    receipts: Limited<ChannelReceipt, 24>,
}

impl ChannelState {
    fn remember_receipt(&mut self, receipt: ChannelReceipt) -> Result<()> {
        let reader = receipt.actor;
        if self
            .receipts
            .iter()
            .filter(|row| row.actor == reader)
            .count()
            == 8
        {
            let retired = self
                .receipts
                .iter()
                .enumerate()
                .find_map(|(index, row)| {
                    (row.actor == reader
                        && self
                            .receipts
                            .iter()
                            .skip(index + 1)
                            .any(|newer| newer.actor == reader && newer.head == row.head))
                    .then_some(row.receipt.wire_id)
                })
                .ok_or(Error::Integrity("channel receipt window"))?;
            self.receipts.retain(|row| row.receipt.wire_id != retired);
        }
        self.receipts.push(receipt).map_err(|_| Error::Quota)
    }
}

#[cfg(test)]
#[test]
fn channel_reaction_receipt_pressure_preserves_each_reader_and_previous_head() -> Result<()> {
    let domain = Domain::Channel {
        room: [1; 32],
        audience: [2; 32],
    };
    let previous = Head {
        epoch: 1,
        id: [3; 32],
    };
    let current = Head {
        epoch: 2,
        id: [4; 32],
    };
    let receipt = |actor: u8, id: u8, head| ChannelReceipt {
        head,
        domain,
        actor: [actor; 32],
        step: u64::from(id),
        receipt: Receipt {
            wire_id: [id; 32],
            event: [id.wrapping_add(100); 32],
            request: [id; 16],
            delivery: group::Delivery::Stored,
            effect: Some(Effect::Applied),
        },
    };
    let mut state = ChannelState::default();
    let a_previous = receipt(5, 1, previous);
    let b_previous = receipt(6, 2, previous);
    state.remember_receipt(a_previous)?;
    state.remember_receipt(b_previous)?;
    for id in 3..=30 {
        state.remember_receipt(receipt(5, id, current))?;
    }
    let restored: ChannelState = group::decode(&packed(&state)?, MAX_VALUE_BYTES)
        .map_err(|_| Error::Integrity("channel receipt test readback"))?;
    assert_eq!(restored.receipts.len(), 9);
    assert!(restored.receipts.contains(&a_previous));
    assert!(restored.receipts.contains(&b_previous));
    assert!(restored.receipts.contains(&receipt(5, 30, current)));
    Ok(())
}

pub(super) fn digest(label: &[u8], value: &impl Serialize) -> Result<Id> {
    Ok(group::digest(label, &packed(value)?))
}

fn packed(value: &impl Serialize) -> Result<Vec<u8>> {
    group::encode(value, MAX_VALUE_BYTES).map_err(|_| Error::Bound("reaction metadata"))
}

fn state_key(label: &[u8], fields: &[u8]) -> Result<Key> {
    let mut address = group::digest(label, fields);
    // The upper half is used by the bounded retention walk in this namespace.
    address[0] &= 0x7f;
    Key::hash(contacts::MAX_CONTEXTS as u8, Namespace::Reaction, address)
}

fn metadata_key() -> Result<Key> {
    state_key(b"kg:vault:reaction-metadata-size/v1", &[])
}

fn watermark_key(domain: Domain, actor: Id) -> Result<Key> {
    state_key(
        b"kg:vault:reaction-watermark/v1",
        &packed(&(domain.id()?, actor))?,
    )
}

fn request_key(request: RequestId) -> Result<Key> {
    state_key(b"kg:vault:reaction-request/v1", &request)
}

fn effect_key(event: Id) -> Result<Key> {
    state_key(b"kg:vault:reaction-effect/v1", &event)
}

fn outbound_event_key(event: Id) -> Result<Key> {
    state_key(b"kg:vault:reaction-outbound-event/v1", &event)
}

fn desired_key(slot: OwnSlot) -> Result<Key> {
    desired_key_for_id(slot.id()?)
}

fn desired_key_for_id(slot: Id) -> Result<Key> {
    state_key(b"kg:vault:reaction-desired/v1", &slot)
}

fn selection_key(slot: OwnSlot) -> Result<Key> {
    state_key(
        b"kg:vault:reaction-selection/v1",
        &packed(&(slot.domain.id()?, slot.target))?,
    )
}

fn outstanding_key(domain: Domain) -> Result<Key> {
    state_key(b"kg:vault:reaction-outstanding/v1", &domain.id()?)
}

fn status_key(domain: Domain) -> Result<Key> {
    state_key(b"kg:vault:reaction-direct-status/v1", &domain.id()?)
}

fn channel_key(room: Id) -> Result<Key> {
    state_key(b"kg:vault:channel-reaction/v1", &room)
}

fn clear_reserve_key(room: Id) -> Result<Key> {
    state_key(b"kg:vault:group-reaction-clears/v1", &room)
}

fn can_materialize(outstanding: &OutstandingList, domain: Domain, clear: bool) -> bool {
    if matches!(domain, Domain::Channel { .. }) {
        return outstanding.is_empty();
    }
    outstanding.iter().filter(|row| row.clear == clear).count() < if clear { 1 } else { 4 }
}

impl RuntimeRepository {
    pub fn reaction_request(&self, request: RequestId) -> Result<Option<RequestOutcome>> {
        self.read_groups(|work| work.reaction_read(request_key(request)?))
    }

    pub fn reaction_desired(&self, slot: OwnSlot) -> Result<Option<RequestOutcome>> {
        self.read_groups(|work| work.reaction_read(desired_key(slot)?))
    }

    pub fn next_reaction_for_wire(&self, domain: Domain) -> Result<Option<RequestOutcome>> {
        self.read_groups(|work| {
            let pending = work.reaction_pending_index()?;
            let active: OutstandingList = work
                .reaction_read(outstanding_key(domain)?)?
                .unwrap_or_default();
            if can_materialize(&active, domain, true)
                && let Some(clear) = work.funded_clear_front(domain)?
                && (clear.command.slot.domain == domain || matches!(domain, Domain::Direct { .. }))
            {
                return Ok(Some(clear));
            }
            if pending.slots.is_empty() {
                return Ok(None);
            }
            let domain_id = domain.id()?;
            for &slot in pending.slots.iter().filter(|slot| slot.domain == domain_id) {
                let outcome = work.indexed_reaction_intent(slot)?;
                if can_materialize(&active, domain, outcome.command.intent.choice.is_none()) {
                    return Ok(Some(outcome));
                }
            }
            Ok(None)
        })
    }

    pub fn obsolete_room_reaction(
        &self,
        room: Id,
        current: Option<Domain>,
    ) -> Result<Option<RequestOutcome>> {
        self.read_groups(|work| {
            if let Some(clear) = work.funded_clear_front_for_room(room)?
                && Some(clear.command.slot.domain) != current
            {
                return Ok(Some(clear));
            }
            let pending = work.reaction_pending_index()?;
            let current = current.map(Domain::id).transpose()?;
            let Some(slot) = pending
                .slots
                .iter()
                .find(|slot| slot.room == Some(room) && Some(slot.domain) != current)
            else {
                return Ok(None);
            };
            work.indexed_reaction_intent(*slot).map(Some)
        })
    }

    pub fn reaction_effect(&self, event: Id) -> Result<Option<ObservedEffect>> {
        self.read_groups(|work| work.reaction_read(effect_key(event)?))
    }

    pub fn pending_direct_reaction_status(
        &self,
        domain: Domain,
    ) -> Result<Option<(RequestId, Id)>> {
        self.read_groups(|work| {
            let pending: StatusPending =
                work.reaction_read(status_key(domain)?)?.unwrap_or_default();
            for &(request, event) in pending.iter() {
                if work.reaction_outcome(request)?.is_some() {
                    return Ok(Some((request, event)));
                }
            }
            Ok(None)
        })
    }

    pub fn channel_reaction_can_inspect(
        &self,
        domain: Domain,
        actor: Id,
        head: Head,
        step: u64,
        event: Id,
    ) -> Result<bool> {
        self.read_groups(|work| {
            let mark: Option<Watermark> = work.reaction_read(watermark_key(domain, actor)?)?;
            Ok(mark.is_none_or(|mark| {
                if mark.conflict || step < mark.step {
                    return false;
                }
                // Exact ciphertext retries are resolved from the receipt index before this check.
                // Authenticate a distinct same-step claim before treating it as evidence.
                step > mark.step || (mark.head == Some(head) && event != mark.event)
            }))
        })
    }

    pub fn reaction_next_step(&self, domain: Domain, actor: Id) -> Result<u64> {
        self.read_groups(|work| {
            let watermark: Option<Watermark> = work.reaction_read(watermark_key(domain, actor)?)?;
            if watermark.is_some_and(|mark| mark.conflict) {
                return Err(Error::Conflict);
            }
            watermark
                .map_or(0, |mark| mark.step)
                .checked_add(1)
                .ok_or(Error::Bound("reaction counter exhausted"))
        })
    }

    pub fn reaction_choice(&self, slot: OwnSlot) -> Result<Option<Choice>> {
        self.read_groups(|work| {
            let rows: Selections = work
                .reaction_read(selection_key(slot)?)?
                .unwrap_or_default();
            work.visible_reaction(slot.domain, slot.actor, &rows)
        })
    }

    pub fn reaction_totals(&self, slot: OwnSlot, actors: &[Id]) -> Result<[u8; 5]> {
        if actors.len() > 4 {
            return Err(Error::Bound("reaction roster"));
        }
        self.read_groups(|work| {
            let rows: Selections = work
                .reaction_read(selection_key(slot)?)?
                .unwrap_or_default();
            let mut totals = [0; 5];
            for entry in rows.iter().filter(|row| actors.contains(&row.actor)) {
                if let Some(choice) = work.visible_reaction(slot.domain, entry.actor, &rows)? {
                    totals[choice.index()] += 1;
                }
            }
            Ok(totals)
        })
    }

    pub fn group_reaction_has_history_slot(
        &self,
        record: &groups::Record,
        slot: OwnSlot,
        clear: bool,
    ) -> Result<bool> {
        self.read_groups(|work| {
            let reserve = work.group_clear_count(record)?;
            let chosen = work.has_reaction_selection(slot)?;
            let additional = match (clear, chosen) {
                (true, true) => 0,
                (false, false) => 2,
                _ => 1,
            };
            let used = record.events.len() + record.gaps.len() + usize::from(reserve);
            let available = groups::HISTORY_LIMIT - if clear { 0 } else { 256 };
            Ok(used + additional <= available)
        })
    }

    pub fn channel_reaction_pending(
        &self,
        room: Id,
    ) -> Result<(Option<ChannelPending>, Option<ChannelPending>)> {
        self.read_groups(|work| {
            let state: ChannelState = work.reaction_read(channel_key(room)?)?.unwrap_or_default();
            Ok((state.pending, state.previous))
        })
    }

    pub fn channel_reaction_receipt(
        &self,
        room: Id,
        head: Head,
        wire_id: Id,
    ) -> Result<Option<ChannelReceipt>> {
        self.read_groups(|work| {
            let state: ChannelState = work.reaction_read(channel_key(room)?)?.unwrap_or_default();
            Ok(state
                .receipts
                .iter()
                .find(|row| row.head == head && row.receipt.wire_id == wire_id)
                .copied())
        })
    }
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>>
    Work<'_, N, V>
{
    pub(super) fn reaction_outcome(
        &mut self,
        request: RequestId,
    ) -> Result<Option<RequestOutcome>> {
        self.reaction_read(request_key(request)?)
    }

    pub(super) fn reaction_request_for_event(&mut self, event: Id) -> Result<Option<RequestId>> {
        self.reaction_read(outbound_event_key(event)?)
    }

    pub(super) fn check_direct_reaction_target(
        &mut self,
        c: u8,
        spec: &RuntimeContextSpec,
        head: &RuntimeHead,
        intent: Intent,
    ) -> Result<bool> {
        use kilogram_protocol::reactions_v1::Position;
        if intent.audience != direct_domain(spec, head)?.audience()? {
            return Ok(false);
        }
        let Some(target) = self.check_direct_reply_target(c, spec, head, intent.target, true)?
        else {
            return Ok(false);
        };
        Ok(intent.position
            == (Position::Direct {
                role: target.point.role,
                ordinal: target.source_ordinal,
            }))
    }

    pub(super) fn check_room_reaction_target(
        &mut self,
        record: &groups::Record,
        tag: &revisions::RosterTag,
        intent: Intent,
    ) -> Result<bool> {
        use kilogram_protocol::{
            group_files_v1,
            reactions_v1::Position,
            replies_v1::{Scope, Version},
        };
        let Scope::Room { head } = intent.target.scope else {
            return Ok(false);
        };
        let domain = room_domain(record, tag)?;
        if intent.audience != domain.audience()? || !matches!(record.phase, groups::Phase::Active) {
            return Ok(false);
        }
        let channel = matches!(domain, Domain::Channel { .. });
        if !channel && record.head != head {
            return Ok(false);
        }
        let room = record.id();
        let Some((_, row)) = self.application_history(room, intent.target.event)? else {
            return Ok(false);
        };
        let header = row.event.header();
        if row.waiting
            || row.height == 0
            || header.head != head
            || record
                .events
                .binary_search(&groups::Position {
                    event: intent.target.event,
                    epoch: head.epoch,
                    height: row.height,
                })
                .is_err()
        {
            return Ok(false);
        }
        let position = if channel {
            Position::Channel {
                sequence: header.sequence,
            }
        } else {
            Position::Group {
                member: header.member,
                sequence: header.sequence,
            }
        };
        if position != intent.position {
            return Ok(false);
        }
        if let groups::Application::File(file) = &row.event {
            let scope = file.data.scope;
            let leaves = group_files_v1::Audience::new(
                tag.members
                    .iter()
                    .copied()
                    .filter(|leaf| *leaf != scope.author)
                    .collect(),
            )
            .map_err(|_| Error::Conflict)?;
            let current_audience = if channel {
                let Some(file_record) = self.reaction_group_file(room, intent.target.event)? else {
                    return Ok(false);
                };
                let descriptor = file_record.descriptor()?;
                descriptor.scope.is_channel()
                    && descriptor.scope.origin.id == tag.audience.revision
                    && descriptor.scope
                        == (group_files_v1::GroupFileScope {
                            origin: descriptor.scope.origin,
                            ..scope
                        })
            } else {
                !scope.is_channel() && scope.origin == head
            };
            return Ok(intent.target.version == Version::FileCard
                && current_audience
                && scope.group == room
                && tag.members.contains(&scope.author)
                && group_files_v1::audience_digest(&leaves).map_err(|_| Error::Conflict)?
                    == scope.audience);
        }
        if row.event.text().is_none() || self.revision_roster(room, head)?.as_ref() != Some(tag) {
            return Ok(false);
        }
        let chain = self.revision_chain(revisions::Location::Group(room), intent.target.event)?;
        if chain.as_ref().is_some_and(|chain| {
            chain.conflict.is_some() || chain.tip().is_some_and(|node| node.retracted)
        }) {
            return Ok(false);
        }
        let current = chain
            .as_ref()
            .and_then(revisions::Chain::tip)
            .map_or(Version::OriginalText, |node| Version::Edit(node.event));
        Ok(current == intent.target.version)
    }

    fn reaction_read<T: for<'a> Deserialize<'a> + Serialize>(
        &mut self,
        key: Key,
    ) -> Result<Option<T>> {
        self.get(key)?
            .map(|raw| {
                group::decode(&raw, MAX_VALUE_BYTES)
                    .map_err(|_| Error::Integrity("reaction metadata"))
            })
            .transpose()
    }

    fn reaction_write(&mut self, key: Key, value: &impl Serialize) -> Result<()> {
        let value = packed(value)?;
        let previous = self.get(key)?;
        self.update_reaction_metadata(previous.as_deref(), Some(&value))?;
        self.put(key, &value, 0, true)
    }

    fn reaction_remove(&mut self, key: Key) -> Result<()> {
        let previous = self.get(key)?;
        self.update_reaction_metadata(previous.as_deref(), None)?;
        self.remove(key)
    }

    fn update_reaction_metadata(
        &mut self,
        before: Option<&[u8]>,
        after: Option<&[u8]>,
    ) -> Result<()> {
        let charge = |value: Option<&[u8]>| value.map_or(0, |bytes| bytes.len() as u64 + 32);
        let old_charge = charge(before);
        let new_charge = charge(after);
        if old_charge == new_charge {
            return Ok(());
        }
        let key = metadata_key()?;
        let size: u64 = self.reaction_read(key)?.unwrap_or(0);
        let next = size
            .checked_sub(old_charge)
            .ok_or(Error::Integrity("reaction metadata total"))?
            .checked_add(new_charge)
            .ok_or(Error::Quota)?;
        if next
            .checked_add(self.clear_fund_canonical()?)
            .is_none_or(|total| total > METADATA_LIMIT)
        {
            return Err(Error::Quota);
        }
        self.put(key, &packed(&next)?, 0, true)
    }

    fn reaction_near_metadata_limit(&mut self) -> Result<bool> {
        let used = self.reaction_read::<u64>(metadata_key()?)?.unwrap_or(0);
        Ok(used
            .checked_add(self.clear_fund_canonical()?)
            .is_none_or(|total| total >= METADATA_LIMIT - METADATA_RESERVE))
    }

    fn reaction_pending_index(&mut self) -> Result<Pending> {
        Ok(self
            .reaction_read(state_key(b"kg:vault:reaction-pending/v1", &[])?)?
            .unwrap_or_default())
    }

    fn indexed_reaction_intent(&mut self, slot: PendingSlot) -> Result<RequestOutcome> {
        let outcome: RequestOutcome = self
            .reaction_read(desired_key_for_id(slot.slot)?)?
            .ok_or(Error::Integrity("missing reaction intent"))?;
        if PendingSlot::for_slot(outcome.command.slot)? != slot
            || outcome.state != RequestState::Desired
        {
            return Err(Error::Integrity("reaction intent index binding"));
        }
        Ok(outcome)
    }

    pub(super) fn group_clear_count(&mut self, record: &groups::Record) -> Result<u16> {
        Ok(self
            .reaction_read::<ClearReserve>(clear_reserve_key(record.id())?)?
            .filter(|reserve| reserve.head == record.head)
            .map_or(0, |reserve| reserve.count))
    }

    pub(super) fn has_reaction_selection(&mut self, slot: OwnSlot) -> Result<bool> {
        let rows: Selections = self
            .reaction_read(selection_key(slot)?)?
            .unwrap_or_default();
        Ok(rows.iter().any(|entry| entry.actor == slot.actor))
    }

    fn visible_reaction(
        &mut self,
        domain: Domain,
        actor: Id,
        rows: &Selections,
    ) -> Result<Option<Choice>> {
        let Some(row) = rows.iter().find(|row| row.actor == actor) else {
            return Ok(None);
        };
        let watermark: Option<Watermark> = self.reaction_read(watermark_key(domain, actor)?)?;
        Ok((!watermark.is_some_and(|mark| mark.conflict)).then_some(row.choice))
    }

    pub(super) fn update_group_clear_reserve(
        &mut self,
        record: &groups::Record,
        before: bool,
        after: bool,
    ) -> Result<()> {
        if before == after {
            return Ok(());
        }
        let key = clear_reserve_key(record.id())?;
        let count = self.group_clear_count(record)?;
        let count = if after {
            count.checked_add(1)
        } else {
            count.checked_sub(1)
        }
        .ok_or(Error::Integrity("group reaction clear reserve"))?;
        if count == 0 {
            return self.reaction_remove(key);
        }
        self.reaction_write(
            key,
            &ClearReserve {
                head: record.head,
                count,
            },
        )
    }

    pub(super) fn check_reaction_desired(&mut self, command: &SetDesired) -> Result<()> {
        if !self.root.layout.reactions() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        command
            .intent
            .check()
            .map_err(|_| Error::Bound("reaction intent"))?;
        if command.request == [0; 16]
            || command.expected == u64::MAX
            || command.slot.target != command.intent.target
            || command.slot.domain.audience()? != command.intent.audience
        {
            return Err(Error::Conflict);
        }
        if let Some(old) = self.reaction_read::<RequestOutcome>(request_key(command.request)?)? {
            return if old.command == *command {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        let mut global = Key::request(0, command.request)?;
        global.namespace = Namespace::GlobalRequest;
        if self.get(global)?.is_some() {
            return Err(Error::Conflict);
        }
        for context in 0..self.root.context_count() as u8 {
            if self.get(Key::request(context, command.request)?)?.is_some() {
                return Err(Error::Conflict);
            }
        }
        self.check_room_request_not_claimed(command.request)?;
        let current: Option<RequestOutcome> = self.reaction_read(desired_key(command.slot)?)?;
        if current.map_or(0, |row| row.revision) != command.expected {
            return Err(Error::Conflict);
        }
        let pending = self.reaction_pending_index()?;
        if !pending
            .slots
            .contains(&PendingSlot::for_slot(command.slot)?)
        {
            if command.intent.choice.is_some()
                && current.is_none()
                && self.reaction_near_metadata_limit()?
            {
                return Err(Error::Quota);
            }
            let limit = if command.intent.choice.is_some() {
                MAX_DESIRED - 8
            } else {
                MAX_DESIRED
            };
            let funded = command.intent.choice.is_none()
                && (self.has_funded_clear(command.slot)? || self.has_queued_clear(command.slot)?);
            if pending.slots.len() >= limit && !funded {
                return Err(Error::Quota);
            }
        }
        Ok(())
    }

    pub(super) fn save_reaction_desired(&mut self, command: SetDesired) -> Result<()> {
        if self
            .reaction_read::<RequestOutcome>(request_key(command.request)?)?
            .is_some()
        {
            return Ok(());
        }
        let mut pending = self.reaction_pending_index()?;
        let slot_index = PendingSlot::for_slot(command.slot)?;
        let funded = command.intent.choice.is_none() && self.has_funded_clear(command.slot)?;
        let uses_clear_queue =
            command.intent.choice.is_none() && (funded || self.has_queued_clear(command.slot)?);
        if command.intent.choice.is_some() {
            self.remove_funded_clear(command.slot)?;
            self.reserve_clear(command.slot)?;
        } else if funded {
            self.spend_clear_fund(command.slot)?;
            pending.slots.retain(|slot| *slot != slot_index);
            self.enqueue_funded_clear(command.slot)?;
        }
        if let Some(mut old) = self.reaction_read::<RequestOutcome>(desired_key(command.slot)?)?
            && old.state == RequestState::Desired
        {
            old.state = RequestState::Superseded;
            self.save_reaction_outcome(old)?;
        }
        let outcome = RequestOutcome {
            command,
            revision: command.expected + 1,
            state: RequestState::Desired,
            effects: [None; 4],
        };
        if !uses_clear_queue && !pending.slots.contains(&slot_index) {
            pending.slots.push(slot_index).map_err(|_| Error::Quota)?;
        }
        self.reaction_write(state_key(b"kg:vault:reaction-pending/v1", &[])?, &pending)?;
        self.save_reaction_outcome(outcome)
    }

    fn save_reaction_outcome(&mut self, outcome: RequestOutcome) -> Result<()> {
        self.reaction_write(request_key(outcome.command.request)?, &outcome)?;
        let key = desired_key(outcome.command.slot)?;
        let current = self.reaction_read::<RequestOutcome>(key)?;
        if current.is_none_or(|current| current.revision <= outcome.revision) {
            self.reaction_write(key, &outcome)?;
        }
        if matches!(
            outcome.state,
            RequestState::Superseded
                | RequestState::Retired
                | RequestState::RetiredOriginal(_)
                | RequestState::Delivered(_)
        ) {
            let key = state_key(b"kg:vault:reaction-receipts/v1", &[])?;
            let mut receipts: Receipts = self.reaction_read(key)?.unwrap_or_default();
            if !receipts.local.contains(&outcome.command.request) {
                if receipts.local.len() == RETAINED_OUTCOMES {
                    let old = receipts.local[0];
                    receipts.local.retain(|entry| *entry != old);
                    if let Some(result) = self.reaction_outcome(old)? {
                        let desired = desired_key(result.command.slot)?;
                        if self
                            .reaction_read::<RequestOutcome>(desired)?
                            .is_some_and(|latest| latest == result)
                        {
                            self.reaction_remove(desired)?;
                        }
                    }
                    self.reaction_remove(request_key(old)?)?;
                }
                receipts
                    .local
                    .push(outcome.command.request)
                    .map_err(|_| Error::Quota)?;
                self.reaction_write(key, &receipts)?;
            }
        }
        Ok(())
    }

    pub(super) fn set_reaction_request_state(
        &mut self,
        request: RequestId,
        state: RequestState,
    ) -> Result<()> {
        let mut outcome: RequestOutcome = self
            .reaction_read(request_key(request)?)?
            .ok_or(Error::Conflict)?;
        let domain = outcome.command.slot.domain;
        let key = outstanding_key(domain)?;
        let mut active: OutstandingList = self.reaction_read(key)?.unwrap_or_default();
        if matches!(state, RequestState::Queued | RequestState::Materialized(_))
            && !active.iter().any(|entry| entry.request == request)
        {
            let clear = outcome.command.intent.choice.is_none();
            if !can_materialize(&active, domain, clear) {
                return Err(Error::Quota);
            }
            active
                .push(Outstanding { request, clear })
                .map_err(|_| Error::Quota)?;
            self.reaction_write(key, &active)?;
        } else if matches!(
            state,
            RequestState::Retired | RequestState::RetiredOriginal(_) | RequestState::Delivered(_)
        ) && active.iter().any(|entry| entry.request == request)
        {
            active.retain(|entry| entry.request != request);
            if active.is_empty() {
                self.reaction_remove(key)?;
            } else {
                self.reaction_write(key, &active)?;
            }
        }
        let pending = self.reaction_read::<RequestOutcome>(desired_key(outcome.command.slot)?)?;
        if pending.is_some_and(|latest| latest.command.request == request) {
            self.remove_funded_clear(outcome.command.slot)?;
            if state == RequestState::Retired && self.has_funded_clear(outcome.command.slot)? {
                self.spend_clear_fund(outcome.command.slot)?;
            }
            let mut index = self.reaction_pending_index()?;
            let slot_index = PendingSlot::for_slot(outcome.command.slot)?;
            index.slots.retain(|slot| *slot != slot_index);
            self.reaction_write(state_key(b"kg:vault:reaction-pending/v1", &[])?, &index)?;
        }
        if matches!(domain, Domain::Direct { .. })
            && let RequestState::Materialized(event) = state
        {
            self.reaction_write(outbound_event_key(event)?, &request)?;
        }
        if matches!(domain, Domain::Direct { .. })
            && let RequestState::Delivered(event) = state
            && outcome.state == RequestState::Materialized(event)
        {
            self.reaction_remove(outbound_event_key(event)?)?;
            let key = status_key(domain)?;
            let mut pending: StatusPending = self.reaction_read(key)?.unwrap_or_default();
            if pending.len() == 16 {
                let first = pending[0];
                pending.retain(|entry| *entry != first);
            }
            pending.push((request, event)).map_err(|_| Error::Quota)?;
            self.reaction_write(key, &pending)?;
        }
        outcome.state = state;
        self.save_reaction_outcome(outcome)
    }

    pub(super) fn check_direct_reaction_result(&mut self, result: DirectResult) -> Result<()> {
        let Domain::Direct { certificates, .. } = result.domain else {
            return Err(Error::Conflict);
        };
        let pending: StatusPending = self
            .reaction_read(status_key(result.domain)?)?
            .unwrap_or_default();
        let outcome = self
            .reaction_outcome(result.request)?
            .ok_or(Error::Conflict)?;
        if !pending.contains(&(result.request, result.event))
            || outcome.command.slot.domain != result.domain
            || outcome.command.slot.actor == result.peer
            || !certificates.contains(&result.peer)
            || outcome.state != RequestState::Delivered(result.event)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(super) fn apply_direct_reaction_result(&mut self, result: DirectResult) -> Result<()> {
        let key = status_key(result.domain)?;
        if let Some(effect) = result.effect {
            self.save_peer_reaction_effect(result.request, result.event, result.peer, effect)?;
        }
        let mut pending: StatusPending = self.reaction_read(key)?.ok_or(Error::Conflict)?;
        pending.retain(|entry| *entry != (result.request, result.event));
        if pending.is_empty() {
            self.reaction_remove(key)
        } else {
            self.reaction_write(key, &pending)
        }
    }

    pub(super) fn save_peer_reaction_effect(
        &mut self,
        request: RequestId,
        event: Id,
        peer: Id,
        effect: Effect,
    ) -> Result<()> {
        let mut outcome = self.reaction_outcome(request)?.ok_or(Error::Conflict)?;
        match outcome.state {
            RequestState::Materialized(id)
            | RequestState::Delivered(id)
            | RequestState::RetiredOriginal(id)
                if id == event =>
            {
                ()
            }
            _ => return Err(Error::Conflict),
        }
        if let Some(old) = outcome
            .effects
            .iter()
            .flatten()
            .find(|row| row.peer == peer)
        {
            return if old.effect == effect {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        let slot = outcome
            .effects
            .iter_mut()
            .find(|slot| slot.is_none())
            .ok_or(Error::Quota)?;
        *slot = Some(PeerEffect { peer, effect });
        self.save_reaction_outcome(outcome)
    }

    pub(super) fn check_retire_reaction_intent(
        &mut self,
        request: RequestId,
        domain: Domain,
    ) -> Result<()> {
        let outcome = self.reaction_outcome(request)?.ok_or(Error::Conflict)?;
        if outcome.command.slot.domain != domain
            || !matches!(outcome.state, RequestState::Desired | RequestState::Retired)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(super) fn apply_reaction(
        &mut self,
        domain: Domain,
        actor: Id,
        head: Option<Head>,
        request: RequestId,
        event: Id,
        body: Body,
        target_valid: bool,
    ) -> Result<Effect> {
        if !self.root.layout.reactions() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        body.check()
            .map_err(|_| Error::Integrity("reaction body"))?;
        if let Some(previous) = self.reaction_read::<ObservedEffect>(effect_key(event)?)? {
            if previous.domain != domain || previous.actor != actor || previous.request != request {
                return Err(Error::Conflict);
            }
            return Ok(previous.effect);
        }
        let key = watermark_key(domain, actor)?;
        let watermark: Option<Watermark> = self.reaction_read(key)?;
        let admissible = target_valid && body.intent.audience == domain.audience()?;
        let effect = match watermark {
            Some(mut mark)
                if body.step == mark.step
                    && event != mark.event
                    && mark.admissible
                    && admissible =>
            {
                mark.conflict = true;
                self.reaction_write(key, &mark)?;
                Effect::Conflicted
            }
            Some(mark) if mark.conflict => Effect::Conflicted,
            Some(mark) if body.step <= mark.step => Effect::Superseded,
            mark => {
                let expected = mark.map_or(0, |mark| mark.step).checked_add(1);
                let new_channel_head = matches!(domain, Domain::Channel { .. })
                    && head.is_some_and(|head| {
                        mark.and_then(|mark| mark.head)
                            .is_none_or(|old| head.epoch > old.epoch)
                    });
                if expected != Some(body.step) && !new_channel_head {
                    Effect::Sequence
                } else {
                    let effect = if admissible {
                        self.apply_reaction_selection(
                            OwnSlot {
                                domain,
                                actor,
                                target: body.intent.target,
                            },
                            body.intent,
                        )?
                    } else if target_valid {
                        Effect::AuthorityChanged
                    } else {
                        Effect::TargetUnavailable
                    };
                    if mark.is_none() {
                        self.track_watermark(domain, actor)?;
                    }
                    self.reaction_write(
                        key,
                        &Watermark {
                            step: body.step,
                            event,
                            head,
                            admissible,
                            conflict: false,
                        },
                    )?;
                    effect
                }
            }
        };
        let retention = state_key(b"kg:vault:reaction-receipts/v1", &[])?;
        let mut receipts: Receipts = self.reaction_read(retention)?.unwrap_or_default();
        if receipts.peer.len() == RETAINED_OUTCOMES {
            let old = receipts.peer[0];
            receipts.peer.retain(|entry| *entry != old);
            self.reaction_remove(effect_key(old)?)?;
        }
        receipts.peer.push(event).map_err(|_| Error::Quota)?;
        self.reaction_write(retention, &receipts)?;
        self.reaction_write(
            effect_key(event)?,
            &ObservedEffect {
                domain,
                actor,
                request,
                event,
                effect,
            },
        )?;
        Ok(effect)
    }

    fn apply_reaction_selection(&mut self, slot: OwnSlot, intent: Intent) -> Result<Effect> {
        let key = selection_key(slot)?;
        let mut rows: Selections = self.reaction_read(key)?.unwrap_or_default();
        let exists = rows.iter().any(|entry| entry.actor == slot.actor);
        let total = state_key(b"kg:vault:reaction-active-count/v1", &[])?;
        let mut count: u32 = self.reaction_read(total)?.unwrap_or(0);
        match (exists, intent.choice) {
            (false, Some(_)) if count >= ACTIVE_LIMIT || self.reaction_near_metadata_limit()? => {
                if self.has_funded_clear(slot)? {
                    self.spend_clear_fund(slot)?;
                }
                return Ok(Effect::Capacity);
            }
            (false, Some(choice)) => {
                if rows.len() == 4 {
                    return Ok(Effect::Capacity);
                }
                count += 1;
                rows.push(Selection {
                    actor: slot.actor,
                    choice,
                })
                .map_err(|_| Error::Quota)?;
                self.reaction_write(total, &count)?;
                if rows.len() == 1 {
                    self.track_selection(slot.domain, intent, true)?;
                }
            }
            (true, Some(choice)) => {
                let row = rows
                    .iter_mut()
                    .find(|entry| entry.actor == slot.actor)
                    .ok_or(Error::Conflict)?;
                row.choice = choice;
            }
            (true, None) => {
                count = count
                    .checked_sub(1)
                    .ok_or(Error::Integrity("reaction active count"))?;
                rows.retain(|entry| entry.actor != slot.actor);
                self.reaction_write(total, &count)?;
            }
            (false, None) => return Ok(Effect::Applied),
        }
        if rows.is_empty() {
            self.reaction_remove(key)?;
            self.track_selection(slot.domain, intent, false)?;
        } else {
            self.reaction_write(key, &rows)?;
        }
        Ok(Effect::Applied)
    }

    pub(super) fn apply_channel_reaction(
        &mut self,
        record: &groups::Record,
        previous: Option<&groups::Record>,
        change: Option<ChannelChange>,
    ) -> Result<()> {
        if !self.root.layout.reactions() {
            return if change.is_none() {
                Ok(())
            } else {
                Err(Error::UnsupportedRuntimeProfile)
            };
        }
        let changed_head =
            previous.is_some_and(|old| old.head != record.head || old.phase != record.phase);
        if change.is_none() && !changed_head {
            return Ok(());
        }
        let room = record.id();
        let key = channel_key(room)?;
        let mut state: ChannelState = self.reaction_read(key)?.unwrap_or_default();
        if changed_head {
            state.previous = state.pending.take();
            if let Some(old) = state.previous {
                self.set_reaction_request_state(
                    old.request,
                    RequestState::RetiredOriginal(old.event),
                )?;
            }
            let next_domain = if record.phase == groups::Phase::Active {
                Some(room_domain(record, &self.group_revision_tag(record)?)?)
            } else {
                None
            };
            state.receipts.retain(|row| {
                Some(row.domain) == next_domain
                    && row.head.epoch.checked_add(1) == Some(record.head.epoch)
            });
            if state
                .previous
                .is_some_and(|pending| Some(pending.domain) != next_domain)
            {
                state.previous = None;
            }
        }
        if let Some(change) = change {
            if record.phase != groups::Phase::Active {
                return Err(Error::Conflict);
            }
            let tag = self.group_revision_tag(record)?;
            let domain = room_domain(record, &tag)?;
            let own = record.local.as_ref().ok_or(Error::Conflict)?;
            let publisher = record
                .roster
                .iter()
                .find(|leaf| leaf.data.peer == record.genesis.data.creator)
                .ok_or(Error::Conflict)?;
            match change {
                ChannelChange::Enqueue { event, wire_id }
                | ChannelChange::Receive { event, wire_id } => {
                    let reader = record
                        .roster
                        .iter()
                        .find(|leaf| leaf.data.id == event.data.reader)
                        .ok_or(Error::Conflict)?;
                    if reader == publisher
                        || event.data.publisher != publisher.data.id
                        || event.data.head != record.head
                        || event.data.channel != room
                        || event
                            .verify(
                                reader.data.peer.device,
                                kilogram_protocol::reactions_v1::CHANNEL_EVENT,
                                kilogram_protocol::reactions_v1::MAX_APPLICATION,
                            )
                            .is_err()
                    {
                        return Err(Error::Conflict);
                    }
                    let actor = room_actor(reader)?;
                    let event_id = ChannelEvent::id(&event).map_err(|_| Error::Conflict)?;
                    let request = event.data.request;
                    let valid =
                        self.check_room_reaction_target(record, &tag, event.data.body.intent)?;
                    if own == reader {
                        if !valid || state.pending.is_some() {
                            return Err(Error::Conflict);
                        }
                        let desired = self.reaction_outcome(request)?.ok_or(Error::Conflict)?;
                        if desired.state != RequestState::Desired
                            || desired.command.slot.actor != actor
                            || desired.command.slot.domain != domain
                            || desired.command.intent != event.data.body.intent
                        {
                            return Err(Error::Conflict);
                        }
                        state.pending = Some(ChannelPending {
                            head: record.head,
                            domain,
                            wire_id,
                            event: event_id,
                            request,
                            publisher: publisher.data.peer,
                        });
                        self.apply_reaction(
                            domain,
                            actor,
                            Some(record.head),
                            request,
                            event_id,
                            event.data.body,
                            valid,
                        )?;
                        self.set_reaction_request_state(
                            request,
                            RequestState::Materialized(event_id),
                        )?;
                    } else if own == publisher {
                        let effect = self.apply_reaction(
                            domain,
                            actor,
                            Some(record.head),
                            request,
                            event_id,
                            event.data.body,
                            valid,
                        )?;
                        state.remember_receipt(ChannelReceipt {
                            head: record.head,
                            domain,
                            actor,
                            step: event.data.body.step,
                            receipt: Receipt {
                                wire_id,
                                event: event_id,
                                request,
                                delivery: group::Delivery::Stored,
                                effect: Some(effect),
                            },
                        })?;
                    } else {
                        return Err(Error::Conflict);
                    }
                }
                ChannelChange::Acknowledge { head, receipt } => {
                    let current = state.pending.is_some_and(|entry| entry.head == head);
                    let slot = if current {
                        &mut state.pending
                    } else {
                        &mut state.previous
                    };
                    let pending = slot.ok_or(Error::Conflict)?;
                    if pending.head != head
                        || pending.domain != domain
                        || pending.publisher != publisher.data.peer
                        || own == publisher
                        || pending.request != receipt.request
                        || pending.event != receipt.event
                        || pending.wire_id != receipt.wire_id
                        || !matches!(
                            receipt.delivery,
                            group::Delivery::Stored | group::Delivery::EpochChanged
                        )
                    {
                        return Err(Error::Conflict);
                    }
                    *slot = None;
                    let result = if receipt.delivery == group::Delivery::Stored {
                        RequestState::Delivered(receipt.event)
                    } else {
                        RequestState::RetiredOriginal(receipt.event)
                    };
                    if let Some(effect) = receipt.effect {
                        if receipt.delivery != group::Delivery::Stored {
                            return Err(Error::Conflict);
                        }
                        self.save_peer_reaction_effect(
                            receipt.request,
                            receipt.event,
                            publisher.data.peer.device,
                            effect,
                        )?;
                    }
                    self.set_reaction_request_state(receipt.request, result)?;
                }
            }
        }
        self.reaction_write(key, &state)
    }
}
