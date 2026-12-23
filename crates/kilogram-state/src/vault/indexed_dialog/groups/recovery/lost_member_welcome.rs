//! Draft protected candidate confirmation. The admitted signed stage is
//! observed first. The ordinary room remains absent while approval is pending.
use super::*;
use kilogram_protocol::scoped_room_recovery_origin_v1::ScopedRoomRecoveryOrigin;

const OBSERVED_WELCOME: &[u8] = b"vault room lost ordinary member observed welcome/v1";
const CONFIRMED_WELCOME: &[u8] = b"vault room lost ordinary member confirmed welcome/v1";
const OBSERVED_CAP: usize = 3 * group::MAX_CONTROL + 12 * 1024;
const CONFIRMED_CAP: usize = OBSERVED_CAP + group::SNAPSHOT_LIMIT + 1024;
pub(in crate::vault::indexed_dialog) const LOST_MEMBER_CONFIRM_OPERATION_LIMIT: usize = CONFIRMED_CAP + 2048;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ObservedLostMemberWelcome {
    pub origin: ScopedRoomRecoveryOrigin,
    pub stage: recovery::LostMemberStagedWelcome,
}

impl ObservedLostMemberWelcome {
    pub fn display(&self) -> Result<Id> {
        let stage = self.stage.display().map_err(|_| Error::Conflict)?;
        let bytes = runtime2::packed(&(stage, &self.origin), OBSERVED_CAP)?;
        Ok(group::digest(b"kg/room-recovery/display-observed-member-welcome/v1", &bytes))
    }

    fn renews(&self, before: &Self, wall: u64) -> bool {
        let mut next = self.stage.issuer_stage.data.clone();
        next.confirmed_at = before.stage.issuer_stage.data.confirmed_at;
        next.expires = before.stage.issuer_stage.data.expires;
        self.origin == before.origin
            && self.stage.checkpoint == before.stage.checkpoint && self.stage.candidate == before.stage.candidate
            && self.stage.after == before.stage.after && self.stage.commit == before.stage.commit
            && self.stage.welcome == before.stage.welcome && self.stage.issuer_readback == before.stage.issuer_readback
            && next == before.stage.issuer_stage.data && wall >= before.stage.issuer_stage.data.expires
            && self.stage.issuer_stage.data.confirmed_at >= before.stage.issuer_stage.data.expires
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ConfirmedLostMemberWelcome {
    pub origin: ScopedRoomRecoveryOrigin,
    pub stage: recovery::LostMemberStagedWelcome,
    pub confirmed: group::Signed<recovery::LostMemberStage>,
    detached_provider: Vec<u8>,
}

impl Drop for ConfirmedLostMemberWelcome {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.detached_provider.zeroize();
    }
}

impl ConfirmedLostMemberWelcome {
    pub fn from_verified_welcome(
        observed: ObservedLostMemberWelcome, confirmed: group::Signed<recovery::LostMemberStage>,
        proof: Zeroizing<Vec<u8>>,
    ) -> Result<Self> {
        if proof.is_empty() || proof.len() > group::SNAPSHOT_LIMIT { return Err(Error::Bound("room candidate Welcome provider")); }
        Ok(Self { origin: observed.origin, stage: observed.stage, confirmed,
            detached_provider: proof.to_vec() })
    }

    pub fn provider(&self) -> Zeroizing<Vec<u8>> { Zeroizing::new(self.detached_provider.clone()) }
}

#[derive(Clone, Serialize)]
pub struct SaveObservedLostMemberWelcome {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub value: ObservedLostMemberWelcome,
}

#[derive(Clone, Serialize)]
pub struct ConfirmLostMemberWelcome {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub displayed: Id,
    pub value: ConfirmedLostMemberWelcome,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn check_lost_member_welcome_observation(
        &mut self, work: &SaveObservedLostMemberWelcome,
    ) -> Result<recovery::VerifiedPolicy> {
        use kilogram_protocol::channels_v1 as wire;

        let settings = self.read_recovery_settings()?;
        if settings.generation != work.settings_generation || !settings.allows(work.scope)
            || work.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room Welcome no longer current"));
        }
        let (room, prepared, _) = self.restored_room_member(work.scope)?.ok_or(Error::OwnerMismatch)?;
        let candidate = self.read_lost_member_candidate(work.scope)?.ok_or(Error::OwnerMismatch)?;
        let kind = if room.channel { wire::Kind::Channel } else { wire::Kind::Group };
        let stage = &work.value.stage;
        if work.value.origin.room() != room.room || stage.checkpoint != candidate.checkpoint
            || stage.candidate != candidate.proposal
            || !(stage.issuer_stage.data.confirmed_at..stage.issuer_stage.data.expires).contains(&work.wall)
        {
            return Err(Error::Conflict);
        }
        let signed = prepared.policy();
        let body = &signed.data;
        let policy = recovery::Policy::verify(signed, prepared.receipts(), &body.members, body.creator, body.roster)
            .map_err(|_| Error::Conflict)?;
        policy.check_scoped_opening(&work.value.origin, kind, room.genesis_digest)
            .map_err(|_| Error::Conflict)?;
        stage.checked(&policy, candidate.prior_creator.as_ref()).map_err(|_| Error::Conflict)?;
        // This live-issuer path uses the exact durable policy roster.
        // A later creator change is handled by the separate continuation.
        if candidate.prior_creator.is_some() || stage.checkpoint.data.roster != body.opening.data.roster {
            return Err(Error::Conflict);
        }
        Ok(policy)
    }

    pub(super) fn read_lost_member_confirmation(&mut self, scope: RecoveryScope) -> Result<Option<ConfirmedLostMemberWelcome>> {
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        self.get(retained_key(room, CONFIRMED_WELCOME)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), CONFIRMED_CAP)).transpose()
    }

    pub(super) fn read_lost_member_welcome(&mut self, scope: RecoveryScope) -> Result<Option<ObservedLostMemberWelcome>> {
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        self.get(retained_key(room, OBSERVED_WELCOME)?)?.map(|raw| runtime2::unpack(&raw, OBSERVED_CAP)).transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_save_lost_member_welcome(&mut self, work: &SaveObservedLostMemberWelcome) -> Result<Option<Vec<u8>>> {
        self.check_lost_member_welcome_observation(work)?;
        let bytes = runtime2::packed(&work.value, OBSERVED_CAP)?;
        if let Some(known) = self.read_lost_member_welcome(work.scope)? {
            if known == work.value { return Ok(None); }
            if !work.value.renews(&known, work.wall) {
                return Err(Error::PolicyRejected("room member stage needs exact reconciliation"));
            }
        }
        Ok(Some(bytes))
    }

    pub(in crate::vault::indexed_dialog) fn save_lost_member_welcome(&mut self, work: &SaveObservedLostMemberWelcome) -> Result<()> {
        let Some(raw) = self.check_save_lost_member_welcome(work)? else { return Ok(()); };
        let room = work.value.origin.room();
        self.put(retained_key(room, OBSERVED_WELCOME)?, &raw, (OBSERVED_CAP - raw.len()) as u64, true)
    }

    pub(in crate::vault::indexed_dialog) fn check_confirm_lost_member_welcome(&mut self, work: &ConfirmLostMemberWelcome) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let observed = self.read_lost_member_welcome(work.scope)?.ok_or(Error::OwnerMismatch)?;
        let value = &work.value;
        let stored = self.read_lost_member_candidate(work.scope)?.ok_or(Error::OwnerMismatch)?;
        let approval = SaveObservedLostMemberWelcome { scope: work.scope, settings_generation: work.settings_generation,
            wall: work.wall, value: observed.clone() };
        let policy = self.check_lost_member_welcome_observation(&approval)?;
        if observed.origin != value.origin || observed.stage != value.stage
            || value.detached_provider.is_empty() || value.detached_provider.len() > group::SNAPSHOT_LIMIT
            || observed.display()? != work.displayed
        {
            return Err(Error::Conflict);
        }
        let checked = observed.stage.checked(&policy, stored.prior_creator.as_ref()).map_err(|_| Error::Conflict)?;
        checked.check_confirmed(&observed.stage.issuer_stage, &value.confirmed,
            &observed.stage.after, &observed.stage.commit, &observed.stage.welcome).map_err(|_| Error::Conflict)?;
        let raw = Zeroizing::new(runtime2::packed(value, CONFIRMED_CAP)?);
        if let Some(known) = self.read_lost_member_confirmation(work.scope)? {
            let before = Zeroizing::new(runtime2::packed(&known, CONFIRMED_CAP)?);
            if before.as_slice() == raw.as_slice() { return Ok(None); }
            let previous = ObservedLostMemberWelcome { origin: known.origin.clone(), stage: known.stage.clone() };
            if !observed.renews(&previous, work.wall) || known.detached_provider != value.detached_provider {
                return Err(Error::Conflict);
            }
        }
        Ok(Some(raw))
    }

    pub(in crate::vault::indexed_dialog) fn confirm_lost_member_welcome(&mut self, work: &ConfirmLostMemberWelcome) -> Result<()> {
        let Some(raw) = self.check_confirm_lost_member_welcome(work)? else { return Ok(()); };
        let room = work.value.origin.room();
        self.put(retained_key(room, CONFIRMED_WELCOME)?, &raw, (CONFIRMED_CAP - raw.len()) as u64, true)
    }

    pub(super) fn remove_lost_member_confirmation(&mut self, scope: RecoveryScope) -> Result<()> {
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        self.remove(retained_key(room, OBSERVED_WELCOME)?)?;
        self.remove(retained_key(room, CONFIRMED_WELCOME)?)
    }
}

impl RuntimeRepository {
    pub fn room_lost_member_observed_welcome(&self, scope: RecoveryScope) -> Result<Option<ObservedLostMemberWelcome>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| work.read_lost_member_welcome(scope))
    }

    pub fn room_lost_member_confirmation(&self, scope: RecoveryScope) -> Result<Option<ConfirmedLostMemberWelcome>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| work.read_lost_member_confirmation(scope))
    }
}
