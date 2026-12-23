//! Durable local selection for the detached Legacy room conversation.
//! Ordinary writes stay fenced once the selected plan is recorded.
use super::*;

#[derive(Clone, Serialize)]
pub struct StoreLegacyConversion {
    pub room: Id,
    pub settings_generation: u64,
    pub wall: u64,
    pub expected: Option<Id>,
    pub displayed: Id,
    pub pending: Box<LocalConversionStage>,
}

#[derive(Clone, Serialize)]
pub struct CancelLegacyConversion {
    pub room: Id,
    pub settings_generation: u64,
    pub wall: u64,
    pub displayed: Id,
    pub expected: Id,
}

impl LocalConversionStage {
    pub fn stamp(&self) -> Result<Id> {
        let value = Zeroizing::new(runtime2::packed(self, MAX_STAGE)?);
        Ok(group::digest(b"kg/vault/legacy-room-conversion/local-stage/v1", &value))
    }

    pub fn subject(&self) -> Result<Id> {
        let value = runtime2::packed(&(&self.turn.plan, self.consent_version), group::MAX_CONTROL)?;
        Ok(group::digest(b"kg/vault/legacy-room-conversion/local-choice/v1", &value))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(in crate::vault::indexed_dialog) fn check_store_legacy_conversion(&mut self, work: &StoreLegacyConversion) -> Result<bool> {
        if self.root.layout != RootLayout::RuntimeRecovery20
            || self.read_recovery_settings()?.generation != work.settings_generation
            || work.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room conversion choice changed"));
        }
        let current = self.group_record(work.room)?.ok_or(Error::OwnerMismatch)?;
        let pending = &work.pending;
        if pending.subject()? != work.displayed || current.current_scoped()? || pending.turn.plan.room != work.room
            || current.phase != Phase::Active || current.conflict.is_some() || current.closure.is_some()
            || current.pending.is_some() || !current.debts.is_empty() || current.unconfirmed != 0
            || self.room_provider_fenced(work.room, current.head)? && self.read_legacy_conversion(work.room)?.is_none()
        {
            return Err(Error::PolicyRejected("current room is not ready to change participation"));
        }
        pending.check(&current)?;
        let vote = self.read_legacy_conversion_vote(work.room)?.ok_or(Error::OwnerMismatch)?;
        let local = current.local.as_ref().ok_or(Error::OwnerMismatch)?;
        if vote.plan != pending.turn.plan || vote.parent_revision != current.revision
            || vote.generation != pending.consent_version
            || !pending.turn.approvals.iter().any(|approval| approval == &vote.approval && approval.old.data.old == local.data.id)
        {
            return Err(Error::Conflict);
        }
        if let Some(prefix) = &pending.turn.prefix {
            let old = self.channel_epoch(work.room, current.head)?;
            if old.positions != prefix.prefix.data.positions || !old.skipped.is_empty()
                || old.waiting_decision.is_some()
                || old.prefix.as_ref().is_some_and(|known| known != &prefix.prefix)
            {
                return Err(Error::PolicyRejected("room conversion prefix changed"));
            }
        }
        let local = self.read_legacy_local_seat(work.room)?.ok_or(Error::OwnerMismatch)?;
        let chosen = &local.offer.data.seat;
        if local.request.data.request != pending.turn.plan.request
            || pending.turn.plan.seats.iter().find(|row| row.old == chosen.old) != Some(chosen)
        {
            return Err(Error::Conflict);
        }
        if let Some(retained) = self.read_legacy_conversion(work.room)? {
            let actual = retained.stamp()?;
            if actual == pending.stamp()? { return Ok(false); }
            if work.expected != Some(actual) || pending.turn.plan != retained.turn.plan
                || pending.consent_version != retained.consent_version
                || pending.before_revision != retained.before_revision
                || pending.turn.prepared.len() != retained.turn.prepared.len().checked_add(1).ok_or(Error::Conflict)?
                || pending.turn.approvals != retained.turn.approvals || pending.turn.prefix != retained.turn.prefix
            {
                return Err(Error::Conflict);
            }
            for (known, received) in retained.turn.prepared.iter().zip(pending.turn.prepared.iter()) {
                if encode(known)? != encode(received)? { return Err(Error::Conflict); }
            }
        } else if work.expected.is_some() || !pending.turn.prepared.is_empty() {
            return Err(Error::Conflict);
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn store_legacy_conversion(&mut self, work: &StoreLegacyConversion) -> Result<()> {
        if !self.check_store_legacy_conversion(work)? { return Ok(()); }
        let raw = Zeroizing::new(runtime2::packed(&work.pending, MAX_STAGE)?);
        if work.expected.is_none() {
            self.consume_legacy_stage_reserve(work.room)?;
        }
        self.put(retained_key(work.room, STAGED)?, &raw, (MAX_STAGE - raw.len()) as u64, true)?;
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(work.wall);
        self.save_account(&profile)
    }

    pub(in crate::vault::indexed_dialog) fn check_cancel_legacy_conversion(&mut self, work: &CancelLegacyConversion) -> Result<()> {
        let current = self.group_record(work.room)?.ok_or(Error::OwnerMismatch)?;
        let retained = self.read_legacy_local_seat(work.room)?.ok_or(Error::OwnerMismatch)?;
        if self.read_recovery_settings()?.generation != work.settings_generation
            || work.wall < self.account_profile()?.wall_high_water
            || retained.stamp()? != work.expected || self.read_legacy_conversion_vote(work.room)?.is_some()
            || self.read_legacy_conversion(work.room)?.is_some()
        {
            return Err(Error::PolicyRejected("room conversion is already in reconciliation"));
        }
        retained.check(&current, work.displayed)
    }
    pub(in crate::vault::indexed_dialog) fn cancel_legacy_conversion(&mut self, work: &CancelLegacyConversion) -> Result<()> {
        self.check_cancel_legacy_conversion(work)?;
        self.remove_legacy_local_seat(work.room)?;
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(work.wall);
        self.save_account(&profile)
    }
}
