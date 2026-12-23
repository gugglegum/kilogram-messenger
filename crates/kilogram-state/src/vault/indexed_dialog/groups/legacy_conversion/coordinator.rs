//! Persist only the exact old creator's bounded conversion coordination.
use super::*;
use super::conversion_choices::LegacyConversionChoices;
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

const COORDINATOR: &[u8] = b"vault legacy room scoped conversion coordinator/v1";
pub(super) const COORDINATOR_CAP: usize = 6 * group::MAX_CONTROL;

#[derive(Clone, Serialize)]
pub struct StoreLegacyConversionChoices {
    pub room: Id,
    pub wall: u64,
    pub expected: Option<Id>,
    pub value: Box<LegacyConversionChoices>,
}

impl LegacyConversionChoices {
    pub fn stamp(&self) -> Result<Id> {
        let packed = runtime2::packed(self, COORDINATOR_CAP)?;
        Ok(group::digest(b"kg/vault/legacy-room-conversion/coordinator-stamp/v1", &packed))
    }

    pub(super) fn check_successor(&self, before: &Record, prior: Option<&Self>) -> Result<()> {
        let current = conversion::ConversionRequest::verify(&self.request, before.opening()?, before.head, &before.roster)
            .map_err(|_| Error::Conflict)?;
        if let Some(prior) = prior {
            if self.request != prior.request
                || !prior.offers.iter().all(|known| self.offers.contains(known))
                || !prior.approvals.iter().all(|known| self.approvals.contains(known))
                || prior.plan.as_ref().is_some_and(|known| self.plan.as_ref() != Some(known))
                || self.offers.len().saturating_sub(prior.offers.len())
                    + self.approvals.len().saturating_sub(prior.approvals.len())
                    + usize::from(prior.plan.is_none() && self.plan.is_some())
                    + self.progress.successor_count(&prior.progress)? != 1
            {
                return Err(Error::Conflict);
            }
        } else if self.offers.len() != 1 || self.plan.is_some() || !self.approvals.is_empty()
            || self.progress != CoordinatorProgress::default()
        {
            return Err(Error::Conflict);
        }
        if self.offers.windows(2).any(|pair| pair[0].data.seat.old >= pair[1].data.seat.old)
            || self.approvals.windows(2).any(|pair| pair[0].old.data.old >= pair[1].old.data.old)
        {
            return Err(Error::Conflict);
        }
        for offer in self.offers.iter() {
            let old = before.roster.iter().find(|row| row.data.id == offer.data.seat.old).ok_or(Error::Conflict)?;
            current.verify_offer(offer, old.data.peer).map_err(|_| Error::Conflict)?;
        }
        if let Some(plan) = &self.plan {
            if self.candidate_plan(before.opening()?, before.head, &before.roster)?.as_ref() != Some(plan) {
                return Err(Error::Conflict);
            }
            let proof = plan.check(before.opening()?, before.head, &before.roster).map_err(|_| Error::Conflict)?;
            for approval in self.approvals.iter() {
                proof.verify_approval(approval.old.data.old, approval).map_err(|_| Error::Conflict)?;
            }
        } else if !self.approvals.is_empty() {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn legacy_conversion_choices(&mut self, room: Id) -> Result<Option<LegacyConversionChoices>> {
        self.get(retained_key(room, COORDINATOR)?)?.map(|raw| runtime2::unpack(&raw, COORDINATOR_CAP)).transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_store_legacy_conversion_choices(
        &mut self, work: &StoreLegacyConversionChoices,
    ) -> Result<bool> {
        if self.root.layout != RootLayout::RuntimeRecovery20 || work.wall < self.account_profile()?.wall_high_water {
            return Err(Error::PolicyRejected("room conversion coordination changed"));
        }
        let before = self.group_record(work.room)?.ok_or(Error::OwnerMismatch)?;
        let choice = self.read_legacy_local_seat(work.room)?.ok_or(Error::OwnerMismatch)?;
        if before.current_scoped()? || before.phase != Phase::Active
            || before.conflict.is_some() || before.closure.is_some()
            || before.local.as_ref().is_none_or(|own| own.data.peer != before.creator())
            || choice.request != *work.value.request()
        {
            return Err(Error::Conflict);
        }
        let prior = self.legacy_conversion_choices(work.room)?;
        let expected = prior.as_ref().map(LegacyConversionChoices::stamp).transpose()?;
        if Some(work.value.stamp()?) == expected { return Ok(false); }
        if work.expected != expected { return Err(Error::Conflict); }
        let starting = match prior {
            Some(prior) => prior,
            None => LegacyConversionChoices::from_local_choice(&before, &choice)?,
        };
        work.value.check_successor(&before, Some(&starting))?;
        if work.value.progress != CoordinatorProgress::default() {
            let (plan, _) = work.value.fully_approved(before.opening()?, before.head, &before.roster)?
                .ok_or(Error::OwnerMismatch)?;
            let approved = plan.check(before.opening()?, before.head, &before.roster).map_err(|_| Error::Conflict)?;
            let old_epoch = if before.kind()? == kilogram_protocol::channels_v1::Kind::Channel {
                let epoch = self.channel_epoch(work.room, before.head)?;
                if epoch.waiting_decision.is_some() || !epoch.skipped.is_empty() { return Err(Error::Conflict); }
                Some(epoch)
            } else { None };
            let prepared = self.read_legacy_conversion(work.room)?;
            work.value.progress.check(plan, &approved, old_epoch.as_ref().map(|epoch| &epoch.positions[..]),
                prepared.as_ref())?;
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn store_legacy_conversion_choices(
        &mut self, work: &StoreLegacyConversionChoices,
    ) -> Result<()> {
        if !self.check_store_legacy_conversion_choices(work)? { return Ok(()); }
        let raw = runtime2::packed(&work.value, COORDINATOR_CAP)?;
        // This record can grow while participants confirm. Charge its fixed
        // cap from the first accepted offer so it cannot consume a stage reserve.
        self.put(retained_key(work.room, COORDINATOR)?, &raw, (COORDINATOR_CAP - raw.len()) as u64, true)?;
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(work.wall);
        self.save_account(&profile)
    }

    pub(super) fn remove_legacy_conversion_choices(&mut self, room: Id) -> Result<()> {
        if self.legacy_conversion_choices(room)?.is_some() {
            self.remove(retained_key(room, COORDINATOR)?)?;
        }
        Ok(())
    }
}
