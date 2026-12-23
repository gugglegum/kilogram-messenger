//! Candidate final Work. Protected staging and ordinary membership have
//! different entry points. An ordinary application packet cannot invoke this.
use super::*;

const CANDIDATE_CONFIRMED: &[u8] = b"vault room creator confirmed/v1";
const CANDIDATE_RESULT: &[u8] = b"vault room creator committed/v1";

#[derive(Clone, Serialize, Deserialize)]
pub struct CandidateConfirmation {
    pub material: recovery::CreatorStageMaterial,
    pub holder_stage: group::Signed<recovery::Stage>,
    pub confirmed: group::Signed<recovery::Stage>,
}

#[derive(Clone, Serialize)]
pub struct SaveCandidateConfirmation {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub approved: Id,
    pub value: CandidateConfirmation,
}

#[derive(Clone, Serialize)]
pub struct ActivateCreatorCandidate {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub certificate: recovery::ConfirmedCreatorLeaf,
    pub group: Box<Apply>,
    pub channel: Option<Box<ChannelApply>>,
}

impl CandidateConfirmation {
    pub fn display(&self) -> Result<Id> {
        Ok(group::digest(
            b"kg/room-recovery/display-stage/v1",
            &encode(&(&self.holder_stage, &self.material.origin))?,
        ))
    }

    fn checked(&self, proposal: &CandidateProposal, policy: &recovery::VerifiedPolicy) -> Result<recovery::CheckedIntent> {
        let intent = policy.check_creator_stage_material(
            &self.material, &proposal.selected.intent, &proposal.keys.leaf, &self.holder_stage,
            group::digest(b"kg/room-recovery/key-package/v1", &proposal.keys.package),
        ).map_err(|_| Error::Conflict)?;
        intent.check_stage(&self.holder_stage, &self.confirmed).map_err(|_| Error::Conflict)?;
        Ok(intent)
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn room_candidate_confirmation(&mut self, room: Id) -> Result<Option<CandidateConfirmation>> {
        self.get(retained_key(room, CANDIDATE_CONFIRMED)?)?
            .map(|raw| runtime2::unpack(&raw, META_CAP))
            .transpose()
    }

    fn room_candidate_result(&mut self, room: Id) -> Result<Option<recovery::ConfirmedCreatorLeaf>> {
        self.get(retained_key(room, CANDIDATE_RESULT)?)?
            .map(|raw| runtime2::unpack(&raw, META_CAP))
            .transpose()
    }

    pub(super) fn candidate_work(
        &mut self,
        scope: RecoveryScope,
        settings_generation: u64,
        wall: u64,
    ) -> Result<(Id, CandidateProposal, recovery::VerifiedPolicy)> {
        let settings = self.read_recovery_settings()?;
        if settings.generation != settings_generation || !settings.allows(scope)
            || wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room candidate permission changed"));
        }
        let (room, prepared, _) = self.restored_creator_room(scope)?.ok_or(Error::OwnerMismatch)?;
        let selected = self.read_room_candidate_intent(room.room)?.ok_or(Error::OwnerMismatch)?;
        let proposal = self.check_room_candidate(scope, selected)?;
        let pinned = prepared.policy();
        let known = &pinned.data;
        let policy = recovery::Policy::verify(pinned, prepared.receipts(), &known.members, known.creator, known.roster)
            .map_err(|_| Error::Conflict)?;
        Ok((room.room, proposal, policy))
    }

    pub(in crate::vault::indexed_dialog) fn check_save_candidate_confirmation(
        &mut self,
        save: &SaveCandidateConfirmation,
    ) -> Result<bool> {
        let (room, proposal, policy) = self.candidate_work(save.scope, save.settings_generation, save.wall)?;
        let observed = self.observed_room_candidate_stage(room)?.ok_or(Error::OwnerMismatch)?;
        if observed.material != save.value.material || observed.holder_stage != save.value.holder_stage {
            return Err(Error::Conflict);
        }
        save.value.checked(&proposal, &policy)?;
        if save.value.display()? != save.approved {
            return Err(Error::Conflict);
        }
        if let Some(known) = self.room_candidate_confirmation(room)? {
            if known.confirmed == save.value.confirmed && known.holder_stage == save.value.holder_stage
                && known.material == save.value.material
            {
                return Ok(false);
            }
            return Err(Error::PolicyRejected("previous room stage needs reconciliation"));
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn apply_save_candidate_confirmation(
        &mut self,
        save: &SaveCandidateConfirmation,
    ) -> Result<()> {
        if !self.check_save_candidate_confirmation(save)? { return Ok(()); }
        let RecoveryScope::Room { room, .. } = save.scope else { return Err(Error::OwnerMismatch); };
        let raw = runtime2::packed(&save.value, META_CAP)?;
        self.put(retained_key(room, CANDIDATE_CONFIRMED)?, &raw, 0, true)
    }

    pub(in crate::vault::indexed_dialog) fn check_activate_creator_candidate(
        &mut self,
        work: &ActivateCreatorCandidate,
    ) -> Result<bool> {
        let RecoveryScope::Room { room, .. } = work.scope else { return Err(Error::OwnerMismatch); };
        if let Some(known) = self.room_candidate_result(room)? {
            if known == work.certificate { return Ok(false); }
            return Err(Error::Conflict);
        }
        let (_, proposal, policy) = self.candidate_work(work.scope, work.settings_generation, work.wall)?;
        let saved = self.room_candidate_confirmation(room)?.ok_or(Error::OwnerMismatch)?;
        let staged = saved.checked(&proposal, &policy)?;
        let proof = &work.certificate;
        if proposal.selected.intent != proof.intent || proposal.keys.leaf != proof.proof
            || saved.holder_stage != proof.holder_stage || saved.confirmed != proof.candidate_stage
        {
            return Err(Error::Conflict);
        }
        let decision = staged.check_decision(&proof.holder_stage.data, &proof.decision).map_err(|_| Error::Conflict)?;
        let next = &work.group.record;
        let prior = &saved.material;
        let old_creator = prior.before.iter().find(|row| row.data.id == proposal.selected.intent.data.old_leaf)
            .ok_or(Error::OwnerMismatch)?.data.peer;
        let successor = proposal.keys.leaf.leaf().data.peer;
        let mut history = CreatorHistory::default();
        let origin = RoomOrigin::from(prior.origin.clone());
        history.append(origin.first_known_creator(), next.head, CreatorReplacement {
            parent: proposal.selected.intent.data.parent,
            child: saved.holder_stage.data.head,
            before: old_creator,
            after: successor,
            decision,
        })?;
        if next.origin != origin || next.head != saved.holder_stage.data.head
            || next.creator_history != history || next.creator() != successor
            || next.roster != prior.after || next.local.as_ref() != Some(proposal.keys.leaf.leaf())
            || next.phase != Phase::Active || next.pending.is_some() || !next.frontier.is_empty()
            || !next.events.is_empty() || !next.gaps.is_empty() || !next.seen.is_empty()
            || !next.debts.is_empty() || !next.transitions.is_empty()
            || next.closure.is_some() || next.conflict.is_some() || next.unconfirmed != 0
            || work.group.before.is_some() || work.group.request.is_some()
            || !work.group.history.is_empty() || !work.group.abandoned.is_empty()
            || !work.group.delivery.is_empty() || !work.group.enqueue.is_empty() || !work.group.discard.is_empty()
            || !matches!(&work.group.secrets, SecretChange::Replace(raw)
                if group::scoped::borrowed_recovered_snapshot(raw).is_ok_and(|value| value.is_some()))
            || work.channel.is_some() != (next.kind()? == kilogram_protocol::channels_v1::Kind::Channel)
        {
            return Err(Error::Conflict);
        }
        self.group_check_with_creator_replacement(&work.group, true)?;
        if let Some(channel) = &work.channel {
            self.check_channel_apply(&work.group, channel)?;
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn apply_activate_creator_candidate(
        &mut self,
        work: ActivateCreatorCandidate,
    ) -> Result<()> {
        if !self.check_activate_creator_candidate(&work)? { return Ok(()); }
        let room = work.group.record.id();
        let (_, proposal, _) = self.candidate_work(work.scope, work.settings_generation, work.wall)?;
        let (_, prepared, _) = self.restored_creator_room(work.scope)?.ok_or(Error::OwnerMismatch)?;
        let prior = RecoveryPolicyProof { policy: prepared.policy().clone(), receipts: group::Limited::new(prepared.receipts().to_vec()).map_err(|_| Error::Conflict)? };
        self.save_creator_continuation(&work.group.record, work.scope, &proposal, prior, work.certificate.clone())?;
        let raw = runtime2::packed(&work.certificate, META_CAP)?;
        self.put(retained_key(room, CANDIDATE_RESULT)?, &raw, 0, true)?;
        self.remove(retained_key(room, CANDIDATE_CONFIRMED)?)?;
        self.remove_room_candidate_intent(room)?;
        self.remove_room_candidate_keys(room)?;
        self.remove_observed_room_candidate_stage(room)?;
        self.remove_candidate_renewal(room)?;
        if let Some(channel) = work.channel {
            self.apply_channel(*work.group, *channel)?;
        } else {
            self.group_apply(*work.group)?;
        }
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(work.wall);
        self.save_account(&profile)
    }
}

impl RuntimeRepository {
    pub fn room_candidate_confirmation(&self, room: Id) -> Result<Option<CandidateConfirmation>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.room_candidate_confirmation(room))
    }

    pub fn room_candidate_committed(&self, room: Id) -> Result<Option<recovery::ConfirmedCreatorLeaf>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.room_candidate_result(room))
    }
}
