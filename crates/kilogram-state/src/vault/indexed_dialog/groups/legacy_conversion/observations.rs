//! A live authorized old-carrier observation is separate from local consent.
use super::*;
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

const OBSERVED: &[u8] = b"vault legacy room scoped conversion observed/v1";
pub(super) const OBSERVED_CAP: usize = 2 * group::MAX_CONTROL;

#[derive(Clone, Serialize, Deserialize)]
pub struct ObservedLegacyConversion {
    pub request: group::Signed<conversion::ConversionRequest>,
    pub prior_peer: group::Peer,
    pub old_roster: group::Roster,
    pub observed_plan: Option<conversion::Plan>,
}

#[derive(Clone, Serialize)]
pub struct StoreObservedLegacyConversion {
    pub room: Id,
    pub wall: u64,
    pub expected: Option<Id>,
    pub value: Box<ObservedLegacyConversion>,
}

impl ObservedLegacyConversion {
    pub fn stamp(&self) -> Result<Id> {
        let raw = runtime2::packed(self, OBSERVED_CAP)?;
        Ok(group::digest(b"kg/vault/legacy-room-conversion/observed-choice/v1", &raw))
    }

    fn check(&self, before: &Record) -> Result<()> {
        let local = before.local.as_ref().ok_or(Error::OwnerMismatch)?;
        if before.current_scoped()? || before.phase != Phase::Active
            || before.conflict.is_some() || before.closure.is_some()
            || self.prior_peer != before.creator() || &self.old_roster != &before.roster
            || self.prior_peer == local.data.peer || !before.roster.contains(local)
        {
            return Err(Error::Conflict);
        }
        let request = conversion::ConversionRequest::verify(&self.request, before.opening()?, before.head, &before.roster)
            .map_err(|_| Error::Conflict)?;
        request.place(local.data.id).map_err(|_| Error::Conflict)?;
        if let Some(plan) = &self.observed_plan {
            request.verify_plan(plan).map_err(|_| Error::Conflict)?;
            plan.check(before.opening()?, before.head, &before.roster).map_err(|_| Error::Conflict)?;
        }
        Ok(())
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_observed_legacy_conversion(&mut self, room: Id) -> Result<Option<ObservedLegacyConversion>> {
        self.get(retained_key(room, OBSERVED)?)?.map(|raw| runtime2::unpack(&raw, OBSERVED_CAP)).transpose()
    }

    pub(super) fn remove_legacy_conversion_observation(&mut self, room: Id) -> Result<()> {
        if self.read_observed_legacy_conversion(room)?.is_some() {
            self.remove(retained_key(room, OBSERVED)?)?;
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn check_store_observed_legacy_conversion(
        &mut self, work: &StoreObservedLegacyConversion,
    ) -> Result<bool> {
        if self.root.layout != RootLayout::RuntimeRecovery20 || work.wall < self.account_profile()?.wall_high_water {
            return Err(Error::PolicyRejected("room conversion observation is no longer current"));
        }
        let old = self.group_record(work.room)?.ok_or(Error::OwnerMismatch)?;
        let incoming = &work.value;
        if incoming.request.data.room != work.room { return Err(Error::Conflict); }
        incoming.check(&old)?;
        let Some(prior) = self.read_observed_legacy_conversion(work.room)? else {
            return if work.expected.is_none() && incoming.observed_plan.is_none() { Ok(true) } else { Err(Error::Conflict) };
        };
        if prior.stamp()? == incoming.stamp()? { return Ok(false); }
        if work.expected != Some(prior.stamp()?) || prior.request != incoming.request
            || prior.old_roster != incoming.old_roster || prior.prior_peer != incoming.prior_peer
            || prior.observed_plan.is_some() || incoming.observed_plan.is_none()
        {
            return Err(Error::Conflict);
        }
        let seat = self.read_legacy_local_seat(work.room)?.ok_or(Error::OwnerMismatch)?;
        let plan = incoming.observed_plan.as_ref().ok_or(Error::Conflict)?;
        if seat.request != incoming.request || !plan.seats.contains(&seat.offer.data.seat) {
            return Err(Error::Conflict);
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn store_observed_legacy_conversion(&mut self, work: &StoreObservedLegacyConversion)
        -> Result<()> {
        if !self.check_store_observed_legacy_conversion(work)? { return Ok(()); }
        let raw = runtime2::packed(&work.value, OBSERVED_CAP)?;
        self.put(retained_key(work.room, OBSERVED)?, &raw, 0, true)?;
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(work.wall);
        self.save_account(&profile)
    }
}
