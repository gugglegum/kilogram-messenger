//! A local approval keeps its old writer fenced until exact reconciliation.
use super::*;
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

const VOTE: &[u8] = b"vault legacy room scoped conversion vote/v1";
const VOTE_CAP: usize = 2 * group::MAX_CONTROL;

#[derive(Clone, Serialize, Deserialize)]
pub struct LegacyConversionVote {
    pub plan: conversion::Plan,
    pub approval: conversion::Approval,
    pub generation: u64,
    pub parent_revision: u64,
}

#[derive(Clone, Serialize)]
pub struct StoreLegacyConversionVote {
    pub displayed: Id,
    pub wall: u64,
    pub vote: Box<LegacyConversionVote>,
}

impl LegacyConversionVote {
    pub fn display(request: &group::Signed<conversion::ConversionRequest>, plan: &conversion::Plan,
        previous: Id, generation: u64) -> Result<Id> {
        let bytes = runtime2::packed(&(request, plan, previous, generation), VOTE_CAP)?;
        Ok(group::digest(b"kg/vault/legacy-room-conversion/approve-exact-plan/v1", &bytes))
    }

    fn check(&self, before: &Record, seat: &LegacyLocalSeat, shown: Id) -> Result<()> {
        let local = before.local.as_ref().ok_or(Error::OwnerMismatch)?;
        let selected = conversion::ConversionRequest::verify(&seat.request, before.opening()?, before.head, &before.roster)
            .map_err(|_| Error::Conflict)?;
        selected.verify_plan(&self.plan).map_err(|_| Error::Conflict)?;
        let checked = self.plan.check(before.opening()?, before.head, &before.roster).map_err(|_| Error::Conflict)?;
        if self.parent_revision != before.revision
            || Self::display(&seat.request, &self.plan, local.data.id, self.generation)? != shown
            || self.plan.seats.iter().find(|row| row.old == local.data.id) != Some(&seat.offer.data.seat)
            || !before.roster.contains(local) || self.generation == 0
        {
            return Err(Error::Conflict);
        }
        checked.verify_approval(local.data.id, &self.approval).map_err(|_| Error::Conflict)
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(in crate::vault::indexed_dialog) fn read_legacy_conversion_vote(&mut self, room: Id)
        -> Result<Option<LegacyConversionVote>> {
        self.get(retained_key(room, VOTE)?)?.map(|raw| runtime2::unpack(&raw, VOTE_CAP)).transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_store_legacy_conversion_vote(&mut self, work: &StoreLegacyConversionVote)
        -> Result<bool> {
        let value = &work.vote;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || self.read_recovery_settings()?.generation != value.generation
            || work.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room conversion approval changed"));
        }
        let room = value.plan.room;
        let record = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        if record.current_scoped()? || record.phase != Phase::Active
            || record.pending.is_some() || !record.debts.is_empty() || record.unconfirmed != 0
            || record.closure.is_some() || record.conflict.is_some()
            || self.room_provider_fenced(room, record.head)?
        {
            return Err(Error::PolicyRejected("current room is not ready to change participation"));
        }
        let seat = self.read_legacy_local_seat(room)?.ok_or(Error::OwnerMismatch)?;
        value.check(&record, &seat, work.displayed)?;
        if let Some(retained) = self.read_legacy_conversion_vote(room)? {
            return if retained.plan == value.plan && retained.approval == value.approval
                && retained.generation == value.generation && retained.parent_revision == value.parent_revision
            {
                Ok(false)
            } else {
                Err(Error::Conflict)
            };
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn store_legacy_conversion_vote(&mut self, work: &StoreLegacyConversionVote)
        -> Result<()> {
        if !self.check_store_legacy_conversion_vote(work)? { return Ok(()); }
        let raw = runtime2::packed(&work.vote, VOTE_CAP)?;
        // Admit the largest detached stage before exposing the vote. The write
        // that creates that stage moves the same charge out of this record.
        let reserved = (VOTE_CAP - raw.len()) as u64 + self.value_charge(MAX_STAGE);
        self.put(retained_key(work.vote.plan.room, VOTE)?, &raw, reserved, true)?;
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(work.wall);
        self.save_account(&profile)
    }

    pub(super) fn consume_legacy_stage_reserve(&mut self, room: Id) -> Result<()> {
        let key = retained_key(room, VOTE)?;
        let raw = self.get(key)?.ok_or(Error::OwnerMismatch)?;
        let reserved = VOTE_CAP.checked_sub(raw.len()).ok_or(Error::Bound("legacy conversion vote"))?;
        self.put(key, &raw, reserved as u64, true)
    }

    pub(in crate::vault::indexed_dialog) fn remove_legacy_conversion_vote(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, VOTE)?)?;
        Ok(())
    }
}

impl RuntimeRepository {
    pub fn legacy_conversion_vote(&self, room: Id) -> Result<Option<LegacyConversionVote>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| work.read_legacy_conversion_vote(room))
    }
}
