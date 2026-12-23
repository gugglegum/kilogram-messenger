//! The payload field order stays the same for each protected disk codec.
use super::*;
use kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin;

impl<T> RecordData<T> {
    pub(super) fn with_origin<U>(self, map: impl FnOnce(T) -> U) -> RecordData<U> {
        let Self {
            origin, creator_history, revision, head, roster, local, phase,
            pending, frontier, events, gaps, debts, seen, transitions, closure,
            conflict, unconfirmed,
        } = self;
        RecordData {
            origin: map(origin), creator_history, revision, head, roster, local, phase,
            pending, frontier, events, gaps, debts, seen, transitions, closure,
            conflict, unconfirmed,
        }
    }
}

impl Record {
    pub fn from_opening(origin: group::Signed<group::Genesis>, head: group::Head) -> Self {
        Self::at_origin(RoomOrigin::Original(origin), head)
    }

    pub fn from_admission(origin: group::Signed<AdmissionOrigin>) -> Result<Self> {
        let head = origin.data.head;
        let origin = RoomOrigin::Admitted(Box::new(origin));
        origin.check(head)?;
        Ok(Self::at_origin(origin, head))
    }

    fn at_origin(origin: RoomOrigin, head: group::Head) -> Self {
        Self {
            origin, creator_history: Default::default(), revision: 1, head,
            roster: Default::default(), local: None, phase: Phase::Invited, pending: None,
            frontier: Default::default(), events: Default::default(), gaps: Default::default(),
            debts: Default::default(), seen: Default::default(), transitions: Default::default(),
            closure: None, conflict: None, unconfirmed: 0,
        }
    }

    pub fn genesis_digest(&self) -> Result<Id> {
        self.origin.genesis_digest()
    }

    pub fn opening(&self) -> Result<&group::Signed<group::Genesis>> {
        self.origin.signed_opening()
    }

    pub fn title(&self) -> &str {
        self.origin.display_title()
    }
}

const ADMITTED_MARKER: &[u8] = b"KGROOMREC4\0";

pub(super) fn encode_admitted(record: &Record) -> Result<Option<Vec<u8>>> {
    if !matches!(&record.origin, RoomOrigin::Admitted(_)) { return Ok(None); }
    record.origin.check(record.head)?;
    if record.creator_history.1.is_some() {
        return Err(Error::Integrity("admitted room cannot contain the old mode boundary"));
    }
    let data = encode(&(record, &record.creator_history))?;
    if data.len() > OPERATION_LIMIT - ADMITTED_MARKER.len() {
        return Err(Error::Bound("room admission origin storage"));
    }
    Ok(Some([ADMITTED_MARKER, &data].concat()))
}

pub(super) fn decode_admitted(raw: &[u8]) -> Result<Option<Record>> {
    let Some(data) = raw.strip_prefix(ADMITTED_MARKER) else { return Ok(None); };
    let (value, history) = decode::<(RecordData<Box<group::Signed<AdmissionOrigin>>>, CreatorHistory)>(data)?;
    let mut value = value.with_origin(RoomOrigin::Admitted);
    value.creator_history = history;
    value.origin.check(value.head)?;
    value.validate()?;
    Ok(Some(value))
}
