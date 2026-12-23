//! Creator-side progress of addressed introductions. Neither the local
//! direction publisher seed nor the peer read key is stored here.
use super::*;

const INTRODUCTION_PLAN: &[u8] = b"vault room introduction plan/v1";
const PLAN_BYTES: usize = 16 * 1024;
type RoomPlans = group::Limited<RoomIntroductionPlan, { group::MEMBERS - 1 }>;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReadyRoomDirections {
    pub pair: [group::Signed<recovery::RoomRoute>; 2],
    pub ready: [group::Signed<recovery::ReadyRoute>; 2],
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoomIntroductionPlan {
    pub room: Id,
    pub policy: Id,
    pub revision: u64,
    pub head: group::Head,
    pub request: group::RequestId,
    pub pair: [Id; 2],
    pub announcements: [Option<group::Signed<recovery::Introduction>>; 2],
    pub delivered: [bool; 2],
    pub prepared: Option<ReadyRoomDirections>,
}

#[derive(Clone, Serialize)]
pub struct SaveRoomIntroductionPlan {
    pub expected_revision: u64,
    pub wall: u64,
    pub expected_stamp: Option<Id>,
    pub value: RoomIntroductionPlan,
}

impl RoomIntroductionPlan {
    pub fn from_policy(policy: &recovery::VerifiedPolicy, ready: &recovery::Policy, peer: Id) -> Result<Self> {
        let pair = [ready.holder, peer];
        if pair.contains(&[0; 32]) || pair[0] == pair[1]
            || !ready.members.iter().any(|entry| entry.leaf == peer)
        {
            return Err(Error::Conflict);
        }
        let digest = policy.digest();
        let hashed = group::digest(b"kg/room-recovery/introduction-id/v1", &encode(&(digest, pair))?);
        let mut request = [0; 16];
        request.copy_from_slice(&hashed[..16]);
        if request == [0; 16] { return Err(Error::Conflict); }
        Ok(Self {
            room: ready.room, policy: digest, revision: ready.revision, head: ready.head,
            request, pair, announcements: Default::default(), delivered: [false; 2], prepared: None,
        })
    }

    fn check(&self, policy: &recovery::VerifiedPolicy, subject: &recovery::Policy, wall: u64) -> Result<()> {
        let expected = Self::from_policy(policy, subject, self.pair[1])?;
        if self.room != expected.room || self.policy != expected.policy
            || self.revision != expected.revision || self.head != expected.head
            || self.pair != expected.pair || self.request != expected.request
        {
            return Err(Error::Conflict);
        }
        for (index, row) in self.announcements.iter().enumerate() {
            if let Some(row) = row {
                // Expired introductions remain readable as prior progress.
                // Only a live one can be delivered or used as a dial target.
                policy.check_introduction(self.pair[index], self.pair[1 - index], self.request, row, wall.min(row.data.issued))
                    .map_err(|_| Error::Conflict)?;
            } else if self.delivered[index] {
                return Err(Error::Conflict);
            }
        }
        if let Some(known) = &self.prepared {
            let body = &known.pair[0].data;
            if !self.delivered.iter().all(|value| *value) || body.request != self.request
                || !body.leaves.contains(&self.pair[0]) || !body.leaves.contains(&self.pair[1])
            {
                return Err(Error::Conflict);
            }
            policy.verify_route_ready(known.pair.each_ref(), known.ready.each_ref())
                .map_err(|_| Error::Conflict)?;
        }
        Ok(())
    }

    pub fn stamp(&self) -> Result<Id> {
        Ok(group::digest(b"kg/room-recovery/introduction-plan/v1", &encode(self)?))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn room_introduction_plan(&mut self, room: Id) -> Result<RoomPlans> {
        self.get(retained_key(room, INTRODUCTION_PLAN)?)?
            .map(|raw| runtime2::unpack(&raw, PLAN_BYTES))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn changed_room_introduction_plan(&mut self, save: &SaveRoomIntroductionPlan) -> Result<Option<RoomPlans>> {
        let next = &save.value;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room introduction plan permission changed"));
        }
        let record = self.group_record(next.room)?.ok_or(Error::OwnerMismatch)?;
        let proof = self.room_recovery_policy(next.room)?.ok_or(Error::OwnerMismatch)?;
        let subject = &proof.policy.data;
        let policy = proof.validate(&record, roster_digest(&record)?)?;
        if record.revision != save.expected_revision
            || !record.local.as_ref().is_some_and(|own| own.data.id == subject.creator && own.data.peer == record.creator())
        {
            return Err(Error::Conflict);
        }
        next.check(&policy, subject, save.wall)?;
        let mut rows = self.room_introduction_plan(next.room)?.to_vec();
        if rows.iter().any(|row| row.revision > next.revision) {
            return Err(Error::Integrity("room introduction plan revision"));
        }
        rows.retain(|row| row.revision == next.revision);
        if let Some(index) = rows.iter().position(|row| row.pair == next.pair) {
            let old = &rows[index];
            if old == next { return Ok(None); }
            if save.expected_stamp != Some(old.stamp()?)
                || old.prepared.is_some()
                || old.request != next.request
                || old.policy != next.policy
                || old.announcements != next.announcements && next.delivered != [false, false]
                || old.announcements.iter().zip(&next.announcements).any(|(before, after)| {
                    before.as_ref().is_some_and(|current| after.as_ref().is_none_or(|proposed| {
                        proposed.data.issued < current.data.issued
                            || proposed.data.issued == current.data.issued && proposed != current
                    }))
                })
            {
                return Err(Error::Conflict);
            }
            rows[index] = next.clone();
        } else {
            if save.expected_stamp.is_some() { return Err(Error::Conflict); }
            rows.push(next.clone());
        }
        Ok(Some(group::Limited::new(rows).map_err(|_| Error::Quota)?))
    }

    pub(in crate::vault::indexed_dialog) fn check_save_room_introduction_plan(
        &mut self,
        save: &SaveRoomIntroductionPlan,
    ) -> Result<()> {
        self.changed_room_introduction_plan(save).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn save_room_introduction_plan(
        &mut self,
        save: &SaveRoomIntroductionPlan,
    ) -> Result<()> {
        let Some(rows) = self.changed_room_introduction_plan(save)? else { return Ok(()); };
        let raw = runtime2::packed(&rows, PLAN_BYTES)?;
        self.put(retained_key(save.value.room, INTRODUCTION_PLAN)?, &raw, 0, true)
    }
}

impl RuntimeRepository {
    pub fn room_introduction_plan(&self, room: Id, peer: Id) -> Result<Option<RoomIntroductionPlan>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| Ok(work.room_introduction_plan(room)?.iter()
            .find(|row| row.pair[1] == peer).cloned()))
    }

    pub fn room_intro_plan_complete(&self, room: Id, pair: &[Id; 2]) -> Result<bool> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(false); }
        self.read_groups(|work| {
            let record = work.group_record(room)?.ok_or(Error::OwnerMismatch)?;
            let proof = work.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
            let policy = proof.validate(&record, roster_digest(&record)?)?;
            let rows = work.room_introduction_plan(room)?;
            Ok(rows.iter().any(|row| row.pair == *pair && row.policy == policy.digest()
                && row.prepared.is_some()))
        })
    }
}
