//! Issuer side of a lost ordinary member stage. This is separate from the
//! candidate's private KeyPackage state and the previous creator's cutover.
use super::{lost_member_direction::LostMemberIssuerDirection, *};
use zeroize::Zeroize;

const ISSUER_STAGE: &[u8] = b"vault room lost ordinary member issuer stage/v1";
const ISSUER_STAGE_CAP: usize = group::SNAPSHOT_LIMIT + 4 * group::MAX_CONTROL;
pub(in crate::vault::indexed_dialog) const LOST_MEMBER_STAGE_OPERATION_LIMIT: usize = ISSUER_STAGE_CAP + 2048;

#[derive(Clone, Serialize, Deserialize)]
pub struct LostMemberIssuerStage {
    pub staged: recovery::LostMemberStagedWelcome,
    pub provider_stamp: Id,
    pub direction: LostMemberIssuerDirection,
    provider: Vec<u8>,
}

impl Drop for LostMemberIssuerStage {
    fn drop(&mut self) {
        self.provider.zeroize();
    }
}

impl LostMemberIssuerStage {
    pub fn from_replacement(staged: recovery::LostMemberStagedWelcome, before: &[u8],
        provider: Zeroizing<Vec<u8>>, direction: LostMemberIssuerDirection) -> Result<Self> {
        direction.check(&staged)?;
        if provider.is_empty() || provider.len() > group::SNAPSHOT_LIMIT {
            return Err(Error::Bound("lost member replacement provider"));
        }
        let provider_stamp = group::digest(b"kg/room-recovery/staged-provider/v1", before);
        Ok(Self { staged, provider_stamp, direction, provider: provider.to_vec() })
    }

    pub fn provider(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.provider.clone())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SaveLostMemberIssuerStage {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub displayed: Id,
    pub renew: Option<Id>,
    pub sealed: LostMemberIssuerStage,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(in crate::vault::indexed_dialog) fn lost_member_issuer_stage(&mut self, room: Id) -> Result<Option<LostMemberIssuerStage>> {
        self.get(retained_key(room, ISSUER_STAGE)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), ISSUER_STAGE_CAP))
            .transpose()
    }

    fn issuer_lost_member_current(&mut self, save: &SaveLostMemberIssuerStage) -> Result<Record> {
        if self.root.layout != RootLayout::RuntimeRecovery20 { return Err(Error::UnsupportedRuntimeProfile); }
        let RecoveryScope::Room { room, leaf, revision } = save.scope else { return Err(Error::OwnerMismatch); };
        let settings = self.read_recovery_settings()?;
        if settings.generation != save.settings_generation || !settings.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room member return no longer authorized"));
        }
        let row = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let exact_local = row.local.as_ref().is_some_and(|own| {
            own.data.id == leaf && own.data.peer == row.creator() && row.roster.contains(own)
        });
        if row.phase != Phase::Active || row.closure.is_some() || row.conflict.is_some()
            || row.pending.is_some() || !exact_local || row.revision != save.expected_revision
        {
            return Err(Error::OwnerMismatch);
        }
        let policy = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        let body = &policy.policy.data;
        if revision != body.revision || leaf != body.creator {
            return Err(Error::PolicyRejected("original room issuer or policy changed"));
        }
        let validated = policy.validate(&row, roster_digest(&row)?)?;
        let stage = &save.sealed.staged;
        stage.checked(&validated, None).map_err(|_| Error::Conflict)?;
        if stage.checkpoint.data.head != row.head || stage.checkpoint.data.roster != row.roster
            || stage.checkpoint.data.issuer.leaf != leaf
            || !(stage.issuer_stage.data.confirmed_at..stage.issuer_stage.data.expires).contains(&save.wall)
            || save.sealed.provider.is_empty() || save.sealed.provider.len() > group::SNAPSHOT_LIMIT
            || self.room_provider_stamp(room)? != save.sealed.provider_stamp
        {
            return Err(Error::Conflict);
        }
        save.sealed.direction.check(stage)?;
        Ok(row)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_lost_member_issuer(
        &mut self, save: &SaveLostMemberIssuerStage,
    ) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let row = self.issuer_lost_member_current(save)?;
        let raw = Zeroizing::new(runtime2::packed(&save.sealed, ISSUER_STAGE_CAP)?);
        if let Some(known) = self.get(retained_key(row.id(), ISSUER_STAGE)?)?.map(Zeroizing::new) {
            if known == raw { return Ok(None); }
            let retained: LostMemberIssuerStage = runtime2::unpack(&known, ISSUER_STAGE_CAP)?;
            let prior = &retained.staged;
            let next = &save.sealed.staged;
            let mut immutable = next.issuer_stage.data.clone();
            immutable.confirmed_at = prior.issuer_stage.data.confirmed_at;
            immutable.expires = prior.issuer_stage.data.expires;
            if save.renew != Some(prior.display().map_err(|_| Error::Conflict)?)
                || save.renew != Some(save.displayed)
                || save.wall < prior.issuer_stage.data.expires
                || next.issuer_stage.data.confirmed_at != save.wall
                || immutable != prior.issuer_stage.data || prior.checkpoint != next.checkpoint
                || prior.candidate != next.candidate || prior.after != next.after
                || prior.commit != next.commit || prior.welcome != next.welcome
                || prior.issuer_readback != next.issuer_readback || retained.direction != save.sealed.direction
                || retained.provider_stamp != save.sealed.provider_stamp || retained.provider != save.sealed.provider
            {
                return Err(Error::Conflict);
            }
            return Ok(Some(raw));
        }
        if save.renew.is_some() || self.room_provider_fenced(row.id(), row.head)?
            || self.publisher_resume_stage(row.id())?.is_some() || self.unsettled_lost_member_result(&row)?
        {
            return Err(Error::PolicyRejected("different membership operation already staged"));
        }
        let observed = self.check_lost_member_issuer_action(save.scope, save.displayed, save.wall)?;
        if observed.settings_generation != save.settings_generation
            || observed.checkpoint != save.sealed.staged.checkpoint || observed.candidate != save.sealed.staged.candidate
        {
            return Err(Error::Conflict);
        }
        if row.debts.len() + row.roster.len().saturating_sub(2) > DEBT_LIMIT - DEBT_TERMINAL_RESERVE {
            return Err(Error::Quota);
        }
        Ok(Some(raw))
    }

    pub(in crate::vault::indexed_dialog) fn save_lost_member_issuer(&mut self, save: &SaveLostMemberIssuerStage) -> Result<()> {
        let Some(raw) = self.check_save_lost_member_issuer(save)? else { return Ok(()); };
        let room = save.sealed.staged.checkpoint.data.room;
        if save.renew.is_none() {
            let current = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
            self.retire_lost_member_result_location(&current)?;
        }
        self.put(retained_key(room, ISSUER_STAGE)?, &raw,
            (ISSUER_STAGE_CAP - raw.len()) as u64 + super::lost_member_issuer_commit::LOST_MEMBER_RESULT_RESERVE, true)
    }
}

impl RuntimeRepository {
    pub fn room_lost_member_issuer_stage(&self, room: Id) -> Result<Option<LostMemberIssuerStage>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| work.lost_member_issuer_stage(room))
    }
}

impl<'a, N, V> Work<'a, N, V>
where N: ReadableTable<&'static [u8], &'static [u8]>,
      V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn remove_lost_member_issuer_stage(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, ISSUER_STAGE)?)?;
        self.remove_lost_member_observation(room)
    }
}
