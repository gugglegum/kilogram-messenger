//! Protected Welcome verification result. A candidate may reopen this row
//! without a live MLS room. Only its explicit next decision can sign Stage.
use super::*;

const OBSERVED_STAGE: &[u8] = b"vault room observed candidate stage/v1";
const OBSERVED_STAGE_CAP: usize = group::MAX_CONTROL + 24 * 1024;

#[derive(Clone, Serialize)]
pub struct SaveObservedCandidateStage {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub envelope: recovery::CreatorStageEnvelope,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn observed_room_candidate_stage(&mut self, room: Id) -> Result<Option<recovery::CreatorStageEnvelope>> {
        self.get(retained_key(room, OBSERVED_STAGE)?)?
            .map(|raw| runtime2::unpack(&raw, OBSERVED_STAGE_CAP))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_save_candidate_stage(&mut self, save: &SaveObservedCandidateStage) -> Result<bool> {
        let settings = self.read_recovery_settings()?;
        if settings.generation != save.settings_generation || !settings.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room candidate permission changed"));
        }
        let (room, prepared, _) = self.restored_creator_room(save.scope)?.ok_or(Error::OwnerMismatch)?;
        let selected = self.read_room_candidate_intent(room.room)?.ok_or(Error::OwnerMismatch)?;
        let candidate = self.check_room_candidate(save.scope, selected)?;
        let policy = prepared.policy();
        let pinned = &policy.data;
        let policy = recovery::Policy::verify(policy, prepared.receipts(), &pinned.members, pinned.creator, pinned.roster)
            .map_err(|_| Error::Conflict)?;
        let package = group::digest(b"kg/room-recovery/key-package/v1", &candidate.keys.package);
        save.envelope.checked(&policy, &candidate.selected.intent, &candidate.keys.leaf, package)
            .map_err(|_| Error::Conflict)?;
        if let Some(known) = self.observed_room_candidate_stage(room.room)? {
            if known == save.envelope { return Ok(false); }
            return Err(Error::PolicyRejected("previous room stage needs reconciliation"));
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_candidate_stage(&mut self, save: &SaveObservedCandidateStage) -> Result<()> {
        if !self.check_save_candidate_stage(save)? { return Ok(()); }
        let RecoveryScope::Room { room, .. } = save.scope else { return Err(Error::OwnerMismatch); };
        let raw = runtime2::packed(&save.envelope, OBSERVED_STAGE_CAP)?;
        self.put(retained_key(room, OBSERVED_STAGE)?, &raw, 0, true)
    }

    pub(super) fn remove_observed_room_candidate_stage(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, OBSERVED_STAGE)?)
    }
}

impl RuntimeRepository {
    pub fn observed_room_candidate_stage(&self, room: Id) -> Result<Option<recovery::CreatorStageEnvelope>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.observed_room_candidate_stage(room))
    }
}
