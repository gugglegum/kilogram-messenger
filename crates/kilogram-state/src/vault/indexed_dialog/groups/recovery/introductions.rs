use super::*;

const ROOM_INTRODUCTIONS: &[u8] = b"vault room introductions/v1";
const INTRODUCTION_BYTES: usize = 12 * 1024;
type Introductions = group::Limited<RoomIntroductionPair, { group::MEMBERS - 1 }>;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoomIntroductionPair {
    pub local: Id,
    pub peer: Id,
    pub revision: u64,
    pub pair: [group::Signed<recovery::Introduction>; 2],
}

#[derive(Clone, Serialize)]
pub struct SaveRoomIntroductionPair {
    pub expected_revision: u64,
    pub wall: u64,
    pub value: RoomIntroductionPair,
}

impl RoomIntroductionPair {
    pub fn ends_at(&self) -> u64 {
        self.pair[0].data.expires.min(self.pair[1].data.expires)
    }

    fn check(&self, policy: &recovery::VerifiedPolicy, wall: u64) -> Result<()> {
        let members = [self.pair[0].data.member, self.pair[1].data.member];
        if self.local == self.peer || !members.contains(&self.local) || !members.contains(&self.peer)
            || self.pair[0].data.endpoint == self.pair[1].data.endpoint
        {
            return Err(Error::Conflict);
        }
        let request = self.pair[0].data.request;
        policy.check_introduction(members[0], members[1], request, &self.pair[0], wall)
            .map_err(|_| Error::Conflict)?;
        policy.check_introduction(members[1], members[0], request, &self.pair[1], wall)
            .map_err(|_| Error::Conflict)?;
        Ok(())
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn room_introduction_pairs(&mut self, room: Id) -> Result<Introductions> {
        self.get(retained_key(room, ROOM_INTRODUCTIONS)?)?
            .map(|raw| runtime2::unpack(&raw, INTRODUCTION_BYTES))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn checked_room_introductions(&mut self, save: &SaveRoomIntroductionPair) -> Result<Option<Introductions>> {
        if self.root.layout != RootLayout::RuntimeRecovery20
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room introduction permission changed"));
        }
        let value = &save.value;
        let room = value.pair[0].data.room;
        let record = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let proof = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        let subject = &proof.policy.data;
        let policy = proof.validate(&record, roster_digest(&record)?)?;
        if record.revision != save.expected_revision
            || value.revision != subject.revision
            || record.local.as_ref().is_none_or(|own| own.data.id != value.local || !record.roster.contains(own))
            || value.pair[0].data.member != subject.holder
        {
            return Err(Error::Conflict);
        }
        value.check(&policy, save.wall)?;
        let mut rows = self.room_introduction_pairs(room)?.to_vec();
        if rows.iter().any(|entry| entry.revision > value.revision) {
            return Err(Error::Integrity("room introduction revision"));
        }
        rows.retain(|entry| entry.revision == value.revision);
        if let Some(position) = rows.iter().position(|row| row.peer == value.peer) {
            let old = &rows[position];
            if old == value { return Ok(None); }
            if old.pair[0].data.request != value.pair[0].data.request
                || old.pair[0].data.policy != value.pair[0].data.policy
                || old.pair.iter().zip(&value.pair).any(|(before, after)| {
                    after.data.issued < before.data.issued
                        || after.data.issued == before.data.issued && after != before
                })
            {
                return Err(Error::Conflict);
            }
            rows[position] = value.clone();
        } else {
            rows.push(value.clone());
        }
        Ok(Some(group::Limited::new(rows).map_err(|_| Error::Quota)?))
    }

    pub(in crate::vault::indexed_dialog) fn check_save_room_introduction_pair(
        &mut self,
        save: &SaveRoomIntroductionPair,
    ) -> Result<()> {
        self.checked_room_introductions(save).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn save_room_introduction_pair(
        &mut self,
        save: &SaveRoomIntroductionPair,
    ) -> Result<()> {
        let Some(rows) = self.checked_room_introductions(save)? else { return Ok(()); };
        let raw = runtime2::packed(&rows, INTRODUCTION_BYTES)?;
        self.put(retained_key(save.value.pair[0].data.room, ROOM_INTRODUCTIONS)?, &raw, 0, true)
    }
}

impl RuntimeRepository {
    pub fn room_introduction_pairs(&self, room: Id) -> Result<Vec<RoomIntroductionPair>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(Vec::new()); }
        self.read_groups(|work| Ok(work.room_introduction_pairs(room)?.to_vec()))
    }
}
