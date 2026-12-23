//! Protected progress for a delayed reader on the previously prepared
//! reader-holder and holder-publisher routes. No plaintext history or MLS
//! secrets travel through these observations.
use super::*;

const BROKER: &[u8] = b"vault room resume broker/v1";
const OBSERVED_CHECKPOINTS: &[u8] = b"vault channel observed current reader checkpoint/v1";
const BROKER_CAP: usize = group::MAX_CONTROL * 3 + 48 * 1024;
pub(in crate::vault::indexed_dialog) const RESUME_BROKER_OPERATION_LIMIT: usize = BROKER_CAP + 2048;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReaderResumeBroker {
    pub position: recovery::ResumeReaderPosition,
    pub checkpoints: Option<[group::Signed<recovery::ResumeCheckpoint>; 2]>,
    pub stage: Option<Box<recovery::ResumeStageEnvelope>>,
    pub holder_confirmation: Option<group::Signed<recovery::ResumeReaderStage>>,
    pub reader_confirmation: Option<group::Signed<recovery::ResumeReaderStage>>,
}

#[derive(Clone, Serialize)]
pub struct UpdateReaderResumeBroker {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub effect: ReaderResumeBrokerEffect,
}

#[derive(Clone, Serialize)]
pub enum ReaderResumeBrokerEffect {
    ObservePosition(recovery::ResumeReaderPosition),
    SaveCheckpoints(Box<[group::Signed<recovery::ResumeCheckpoint>; 2]>),
    SaveStage(Box<recovery::ResumeStageEnvelope>),
    SaveHolderConfirmation(group::Signed<recovery::ResumeReaderStage>),
    SaveReaderConfirmation(group::Signed<recovery::ResumeReaderStage>),
}

#[derive(Clone, Serialize)]
pub struct SaveObservedResumeCheckpoints {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub checkpoints: [group::Signed<recovery::ResumeCheckpoint>; 2],
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn reader_resume_broker(&mut self, room: Id) -> Result<Option<ReaderResumeBroker>> {
        self.get(retained_key(room, BROKER)?)?.map(|raw| runtime2::unpack(&raw, BROKER_CAP)).transpose()
    }

    pub(super) fn clear_pending_resume_broker(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, BROKER)?)?;
        self.clear_observed_resume_offer(room)
    }

    pub(super) fn clear_reader_resume_checkpoints(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, OBSERVED_CHECKPOINTS)?)
    }

    fn observed_resume_checkpoints(&mut self, room: Id) -> Result<Option<[group::Signed<recovery::ResumeCheckpoint>; 2]>> {
        self.get(retained_key(room, OBSERVED_CHECKPOINTS)?)?.map(|raw| runtime2::unpack(&raw, META_CAP)).transpose()
    }

    fn resume_broker_effect(&mut self, update: &UpdateReaderResumeBroker) -> Result<Option<(Id, ReaderResumeBroker)>> {
        let record = self.resume_current_record(update.scope, update.settings_generation, update.expected_revision, update.wall)?;
        let current = self.resume_current_publisher(update.scope, record)?;
        if current.role != recovery::ResumeRoomRole::Holder { return Err(Error::OwnerMismatch); }
        let room = current.record.id();
        let before = self.reader_resume_broker(room)?;
        let next = match &update.effect {
            ReaderResumeBrokerEffect::ObservePosition(position) => {
                position.selection().map_err(|_| Error::Conflict)?;
                let old = current.policy.exact_member(position.reader).map_err(|_| Error::Conflict)?;
                if !current.record.roster.iter().any(|row| row.data.id == old.leaf && row.data.peer.device == old.device
                    && row.data.peer.certificate == old.floor.digest && &row.data.peer.account == old.floor.authority.as_bytes())
                    || old.device == current.record.creator().device
                    || current.record.local.as_ref().is_some_and(|own| own.data.id == old.leaf)
                    || position.retained.epoch >= current.record.head.epoch
                { return Err(Error::Conflict); }
                if let Some(known) = before.as_ref() {
                    return if known.position == *position { Ok(None) } else { Err(Error::Conflict) };
                }
                ReaderResumeBroker { position: position.clone(), checkpoints: None, stage: None,
                    holder_confirmation: None, reader_confirmation: None }
            }
            effect => {
                let mut known = before.clone().ok_or(Error::OwnerMismatch)?;
                self.update_broker_choices(&current, &mut known, effect, update.wall)?;
                known
            }
        };
        Ok((before.as_ref() != Some(&next)).then_some((room, next)))
    }

    fn update_broker_choices(&mut self, current: &super::resume_stage_store::CurrentResumePublisher,
        state: &mut ReaderResumeBroker, effect: &ReaderResumeBrokerEffect, wall: u64) -> Result<()> {
        use ReaderResumeBrokerEffect::*;
        match effect {
            ObservePosition(_) => return Err(Error::Conflict),
            SaveCheckpoints(selected) => {
                let checkpoint = &selected[0].data;
                if selected[1].data != *checkpoint || checkpoint.reader != state.position.reader
                    || state.position.retained.epoch >= checkpoint.replay_from.epoch
                    || checkpoint.parent != current.record.head || checkpoint.roster != current.record.roster
                    || state.checkpoints.as_ref().is_some_and(|known| known != selected.as_ref())
                { return Err(Error::Conflict); }
                current.policy.check_resume_checkpoint_signature(&current.cutover, &selected[0], recovery::ResumeRoomRole::Publisher)
                    .map_err(|_| Error::Conflict)?;
                current.policy.check_resume_checkpoint_signature(&current.cutover, &selected[1], recovery::ResumeRoomRole::Holder)
                    .map_err(|_| Error::Conflict)?;
                state.checkpoints = Some(*selected.clone());
            }
            SaveStage(envelope) => {
                let observed = self.observed_resume_offer(current.record.id())?.ok_or(Error::OwnerMismatch)?;
                if state.checkpoints.as_ref() != Some(&envelope.checkpoints) || observed.offer != envelope.offer
                    || observed.holder_vote.as_ref() != Some(&envelope.votes[1])
                    || envelope.offer.request.data.recorded_head != state.position.retained
                    || envelope.checkpoints[0].data.parent != current.record.head || envelope.checkpoints[0].data.roster != current.record.roster
                    || !(envelope.publisher_stage.data.offered..envelope.publisher_stage.data.expires).contains(&wall)
                    || state.stage.as_ref().is_some_and(|known| known != envelope && !envelope.is_renewal_of(known))
                { return Err(Error::Conflict); }
                envelope.checked(&current.policy, &current.cutover).map_err(|_| Error::Conflict)?;
                if state.stage.as_ref() != Some(envelope) {
                    state.stage = Some(envelope.clone());
                    state.holder_confirmation = None;
                    state.reader_confirmation = None;
                }
            }
            SaveHolderConfirmation(signed) | SaveReaderConfirmation(signed) => {
                let stage = state.stage.as_ref().ok_or(Error::OwnerMismatch)?;
                let (role, current_vote) = if matches!(effect, SaveHolderConfirmation(_)) {
                    (recovery::ResumeStageRole::Holder, &mut state.holder_confirmation)
                } else {
                    (recovery::ResumeStageRole::Reader, &mut state.reader_confirmation)
                };
                if stage.publisher_stage.data != signed.data || !(signed.data.offered..signed.data.expires).contains(&wall)
                    || current_vote.as_ref().is_some_and(|known| known != signed)
                { return Err(Error::Conflict); }
                let proof = stage.checked(&current.policy, &current.cutover).map_err(|_| Error::Conflict)?;
                proof.check_stage_signature(signed, role).map_err(|_| Error::Conflict)?;
                *current_vote = Some(signed.clone());
            }
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn check_update_resume_broker(&mut self, update: &UpdateReaderResumeBroker) -> Result<()> {
        self.resume_broker_effect(update).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn update_resume_broker(&mut self, update: &UpdateReaderResumeBroker) -> Result<()> {
        let Some((room, next)) = self.resume_broker_effect(update)? else { return Ok(()); };
        let raw = runtime2::packed(&next, BROKER_CAP)?;
        self.put(retained_key(room, BROKER)?, &raw, (BROKER_CAP - raw.len()) as u64, true)?;
        self.set_resume_wall_floor(update.wall)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_observed_resume_checkpoints(&mut self, update: &SaveObservedResumeCheckpoints) -> Result<bool> {
        let RecoveryScope::Room { room, leaf, revision } = update.scope else { return Err(Error::OwnerMismatch); };
        let record = self.resume_current_record(update.scope, update.settings_generation, update.expected_revision, update.wall)?;
        let known = self.room_observed_reader_decision(room)?.ok_or(Error::OwnerMismatch)?;
        let pinned = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        let old = &pinned.policy.data;
        let checkpoint = &update.checkpoints[0].data;
        if old.revision != revision || old.creator == leaf || old.holder == leaf || checkpoint.reader != leaf
            || checkpoint.room != room || update.checkpoints[1].data != *checkpoint
            || !record.local.as_ref().is_some_and(|own| own.data.id == leaf && record.roster.contains(own))
            || record.head.epoch >= checkpoint.replay_from.epoch
        { return Err(Error::Conflict); }
        let policy = recovery::Policy::verify(&pinned.policy, &pinned.receipts, &old.members, old.creator, old.roster)
            .map_err(|_| Error::Conflict)?;
        let (_, decision) = known.check(&policy).map_err(|_| Error::Conflict)?;
        if decision != checkpoint.prior_decision { return Err(Error::Conflict); }
        policy.check_resume_checkpoint_signature(&known.proof, &update.checkpoints[0], recovery::ResumeRoomRole::Publisher)
            .map_err(|_| Error::Conflict)?;
        policy.check_resume_checkpoint_signature(&known.proof, &update.checkpoints[1], recovery::ResumeRoomRole::Holder)
            .map_err(|_| Error::Conflict)?;
        if let Some(prior) = self.observed_resume_checkpoints(room)? {
            if prior == update.checkpoints { return Ok(false); }
            if prior[0].data.parent.epoch >= checkpoint.parent.epoch || self.read_reader_resume_candidate(room)?.is_some() {
                return Err(Error::Conflict);
            }
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_observed_resume_checkpoints(&mut self, update: &SaveObservedResumeCheckpoints) -> Result<()> {
        if self.check_save_observed_resume_checkpoints(update)? {
            let raw = runtime2::packed(&update.checkpoints, META_CAP)?;
            self.put(retained_key(update.checkpoints[0].data.room, OBSERVED_CHECKPOINTS)?, &raw, 0, true)?;
            self.set_resume_wall_floor(update.wall)?;
        }
        Ok(())
    }
}

impl RuntimeRepository {
    pub fn reader_resume_broker(&self, room: Id) -> Result<Option<ReaderResumeBroker>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.reader_resume_broker(room))
    }

    pub fn observed_room_resume_checkpoints(&self, room: Id) -> Result<Option<[group::Signed<recovery::ResumeCheckpoint>; 2]>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.observed_resume_checkpoints(room))
    }
}
