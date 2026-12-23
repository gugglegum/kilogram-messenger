//! Protected projection of the authenticated Legacy conversion boundary.
use super::*;
use kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin;

const MARKER: &[u8] = b"KGROOMREC3\0";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct ModeBoundary {
    genesis: Id,
    creator_change: CreatorReplacement,
    starts: group::Head,
    anchor: group::Signed<AdmissionOrigin>,
    decision: Id,
}

fn genesis_digest(record: &Record) -> Result<Id> {
    record.opening()?;
    record.genesis_digest()
}

impl ModeBoundary {
    pub(super) fn decision(&self) -> Id { self.decision }

    pub(super) fn anchor(&self) -> &group::Signed<AdmissionOrigin> { &self.anchor }

    pub(super) fn check(&self, record: &Record) -> Result<()> {
        AdmissionOrigin::check_retained(&self.anchor).map_err(|_| Error::Integrity("scoped room conversion anchor"))?;
        if self.anchor.data.room != record.id() || self.anchor.data.genesis_digest != self.genesis
            || kilogram_protocol::channels_v1::Kind::from(self.anchor.data.kind) != record.kind()?
            || self.anchor.data.title != record.title() || self.anchor.data.head != self.starts
            || self.anchor.data.creator != self.creator_change.after
            || self.anchor.data.head == record.head && self.anchor.data.roster != record.roster
        {
            return Err(Error::Integrity("scoped room conversion anchor"));
        }
        use kilogram_protocol::channels_v1::Kind;
        let (_, originally_scoped) = Kind::genesis_mode(record.opening()?)
            .map_err(|_| Error::Integrity("room mode genesis"))?;
        if originally_scoped || self.genesis != genesis_digest(record)?
            || self.starts.id == [0; 32] || self.decision == [0; 32]
            || self.creator_change.before != record.origin.first_known_creator()
            || record.creator_history.transition_to(self.creator_change.child) != Some(self.creator_change)
            || self.creator_change.child.epoch >= self.starts.epoch
            || self.starts.epoch > record.head.epoch
            || self.starts.epoch == record.head.epoch && self.starts != record.head
        {
            return Err(Error::Integrity("room mode boundary"));
        }
        Ok(())
    }
}

impl Record {
    /// Interpret the mode at an independently authenticated original or Head.
    /// An epoch by itself is insufficient to authenticate an event.
    pub fn scoped_at(&self, head: group::Head) -> Result<bool> {
        if head.epoch > self.head.epoch || head.epoch == self.head.epoch && head != self.head {
            return Err(Error::Conflict);
        }
        if let Some(boundary) = &self.creator_history.1 {
            boundary.check(self)?;
            if head.epoch == boundary.starts.epoch && head != boundary.starts {
                return Err(Error::Conflict);
            }
            return Ok(head.epoch >= boundary.starts.epoch);
        }
        self.origin.scoped_at(head)
    }

    pub fn current_scoped(&self) -> Result<bool> {
        self.scoped_at(self.head)
    }

    pub(in crate::vault::indexed_dialog) fn finish_scoped_conversion(
        &mut self, before: &Record, creator_change: CreatorReplacement, decision: Id, anchor: group::Signed<AdmissionOrigin>,
    ) -> Result<()> {
        if self.creator_history.1.is_some() || before.current_scoped()? {
            return Err(Error::Conflict);
        }
        self.record_prior_creator_replacement(before, creator_change)?;
        let mode = ModeBoundary { genesis: genesis_digest(before)?, creator_change, starts: self.head, decision, anchor };
        mode.check(self)?;
        self.creator_history.1 = Some(mode);
        Ok(())
    }
}

pub(super) fn encode_converted_record(record: &Record) -> Result<Option<Vec<u8>>> {
    let Some(mode) = &record.creator_history.1 else { return Ok(None); };
    mode.check(record)?;
    let data = encode(&(record, &record.creator_history, mode))?;
    if data.len() > OPERATION_LIMIT - MARKER.len() {
        return Err(Error::Bound("room mode history storage"));
    }
    Ok(Some([MARKER, &data].concat()))
}

pub(super) fn decode_converted_record(raw: &[u8]) -> Result<Option<Record>> {
    let Some(data) = raw.strip_prefix(MARKER) else { return Ok(None); };
    let (value, mut history, mode) = decode::<(RecordData<group::Signed<group::Genesis>>, CreatorHistory, ModeBoundary)>(data)?;
    let mut value = value.with_origin(RoomOrigin::Original);
    history.1 = Some(mode.clone());
    value.creator_history = history;
    mode.check(&value)?;
    Ok(Some(value))
}
