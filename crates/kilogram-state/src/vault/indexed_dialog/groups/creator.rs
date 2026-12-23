//! Protected projection of the room's effective creator. The Genesis stays
//! signed by the initial creator. A replacement exists only after a checked
//! compound MLS/room transaction, never as an ordinary roster update.
use super::*;

const MARKER: &[u8] = b"KGROOMREC2\0";
const MAX_TRANSITIONS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Replacement {
    pub parent: group::Head,
    pub child: group::Head,
    pub before: group::Peer,
    pub after: group::Peer,
    pub decision: Id,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CreatorHistory(
    group::Limited<Replacement, MAX_TRANSITIONS>,
    #[serde(skip)] pub(super) Option<super::mode::ModeBoundary>,
);

impl CreatorHistory {
    pub(super) fn check(&self, genesis: group::Peer, head: group::Head) -> Result<()> {
        let mut creator = genesis;
        let mut previous = None;
        for change in self.0.iter() {
            if change.decision == [0; 32]
                || change.child.id == [0; 32]
                || change.parent.id == [0; 32]
                || change.before != creator
                || change.before == change.after
                || change.parent.epoch.checked_add(1) != Some(change.child.epoch)
                || change.child.epoch > head.epoch
                || change.child.epoch == head.epoch && change.child != head
                || previous.is_some_and(|last: group::Head| {
                    last.epoch > change.parent.epoch
                        || last.epoch == change.parent.epoch && last != change.parent
                })
            {
                return Err(Error::Integrity("effective room creator history"));
            }
            previous = Some(change.child);
            creator = change.after;
        }
        Ok(())
    }

    pub(super) fn latest(&self, genesis: group::Peer) -> group::Peer {
        self.0.last().map_or(genesis, |change| change.after)
    }

    pub(super) fn at(&self, genesis: group::Peer, head: group::Head) -> group::Peer {
        self.0
            .iter()
            .rev()
            .find(|change| change.child.epoch <= head.epoch)
            .map_or(genesis, |change| change.after)
    }

    pub fn transition_to(&self, child: group::Head) -> Option<Replacement> {
        self.0.iter().find(|row| row.child == child).copied()
    }

    pub(super) fn newest_child(&self) -> Option<group::Head> {
        self.0.last().map(|change| change.child)
    }

    pub(super) fn append(
        &mut self,
        genesis: group::Peer,
        after: group::Head,
        change: Replacement,
    ) -> Result<()> {
        self.0.push(change).map_err(|_| Error::Quota)?;
        self.check(genesis, after)
    }
}

pub(super) fn encode_record(record: &Record) -> Result<Vec<u8>> {
    if let Some(raw) = super::origin_codec::encode_admitted(record)? { return Ok(raw); }
    if let Some(raw) = super::mode::encode_converted_record(record)? { return Ok(raw); }
    if record.creator_history.0.is_empty() {
        return encode(record);
    }
    let data = encode(&(record, &record.creator_history))?;
    if data.len() > OPERATION_LIMIT - MARKER.len() {
        return Err(Error::Bound("room role history storage"));
    }
    Ok([MARKER, &data].concat())
}

pub(super) fn decode_record(raw: &[u8]) -> Result<Record> {
    if let Some(record) = super::origin_codec::decode_admitted(raw)? { return Ok(record); }
    if let Some(record) = super::mode::decode_converted_record(raw)? { return Ok(record); }
    if let Some(data) = raw.strip_prefix(MARKER) {
        let (value, history) = decode::<(RecordData<group::Signed<group::Genesis>>, CreatorHistory)>(data)?;
        let mut value = value.with_origin(RoomOrigin::Original);
        if history.0.is_empty() {
            return Err(Error::Integrity("noncanonical room role marker"));
        }
        value.creator_history = history;
        Ok(value)
    } else {
        Ok(decode::<RecordData<group::Signed<group::Genesis>>>(raw)?.with_origin(RoomOrigin::Original))
    }
}

impl Record {
    /// Constructs the proposed effect. Only the compound room-recovery Work
    /// can persist a different effective creator and it rechecks the proof.
    pub fn record_creator_replacement(&mut self, before: &Record, creator: group::Peer, decision: Id) -> Result<()> {
        self.record_prior_creator_replacement(before, Replacement {
            parent: before.head, child: self.head, before: before.creator(), after: creator, decision,
        })
    }

    /// Builds the proposed record after a certified earlier replacement and
    /// a later reader resumption. Vault still verifies the exact chain proof.
    pub fn record_prior_creator_replacement(&mut self, before: &Record, replacement: Replacement) -> Result<()> {
        if self.origin != before.origin
            || before.phase != Phase::Active || self.phase != Phase::Active
            || self.creator_history != before.creator_history
            || replacement.before != before.creator()
            || before.head.epoch > replacement.parent.epoch
            || (before.head.epoch == replacement.parent.epoch && before.head != replacement.parent)
            || !self.roster.iter().any(|leaf| leaf.data.peer == replacement.after)
        {
            return Err(Error::Conflict);
        }
        self.creator_history.append(before.origin.first_known_creator(), self.head, replacement)
    }
}
