//! Install the publisher-confirmed result at the holder and retain a bounded
//! terminal-only path for the exact reader that still holds its old profile.
use super::*;

const HOLDER_RECEIPT: &[u8] = b"vault room resume holder receipt/v1";
const HOLDER_CAP: usize = group::MAX_CONTROL * 3 + 48 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct HolderResumeReceipt {
    pub scope: RecoveryScope,
    pub envelope: recovery::ResumeStageEnvelope,
    pub receipt: recovery::ResumeReceipt,
    pub installed: u64,
    pub receipt_until: u64,
}

#[derive(Clone, Serialize)]
pub struct ApplyReaderResumeAtHolder {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub receipt: recovery::ResumeReceipt,
    pub applied: Box<Apply>,
    pub channel: Box<ChannelApply>,
}

fn receipt_key(room: Id, reader: Id) -> Result<Key> {
    let subject = group::digest(HOLDER_RECEIPT, &encode(&(room, reader))?);
    retained_key(room, &subject)
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn resume_holder_receipt(&mut self, room: Id, old_reader: Id) -> Result<Option<HolderResumeReceipt>> {
        self.get(receipt_key(room, old_reader)?)?.map(|raw| runtime2::unpack(&raw, HOLDER_CAP)).transpose()
    }

    fn holder_resume_effect(&mut self, update: &ApplyReaderResumeAtHolder) -> Result<Option<HolderResumeReceipt>> {
        let RecoveryScope::Room { room, .. } = update.scope else { return Err(Error::OwnerMismatch); };
        for member in self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?.policy.data.members.iter() {
            if let Some(retained) = self.resume_holder_receipt(room, member.leaf)?
                && retained.receipt.committed.data.request == update.receipt.committed.data.request
            {
                return if retained.receipt == update.receipt && retained.scope == update.scope { Ok(None) } else { Err(Error::Conflict) };
            }
        }
        let record = self.resume_current_record(update.scope, update.settings_generation, update.expected_revision, update.wall)?;
        let current = self.resume_current_publisher(update.scope, record)?;
        if current.role != recovery::ResumeRoomRole::Holder { return Err(Error::OwnerMismatch); }
        let broker = self.reader_resume_broker(room)?.ok_or(Error::OwnerMismatch)?;
        let envelope = broker.stage.ok_or(Error::OwnerMismatch)?;
        let prior = &current.record;
        let next = &update.applied.record;
        if envelope.checkpoints[0].data.parent != prior.head || envelope.checkpoints[0].data.roster != prior.roster
            || envelope.publisher_stage != update.receipt.confirmations[0]
            || broker.holder_confirmation.as_ref() != Some(&update.receipt.confirmations[1])
            || broker.reader_confirmation.as_ref() != Some(&update.receipt.confirmations[2])
        { return Err(Error::Conflict); }
        let proof = envelope.checked(&current.policy, &current.cutover).map_err(|_| Error::Conflict)?;
        let stage = &envelope.publisher_stage.data;
        let membership = proof.check_stage(stage, update.receipt.confirmations.each_ref()).map_err(|_| Error::Conflict)?;
        proof.check_committed(stage, membership, &update.receipt.committed).map_err(|_| Error::Conflict)?;
        if next.origin != prior.origin || next.creator_history != prior.creator_history || next.head != stage.head
            || next.roster != envelope.after || next.local != prior.local || next.phase != prior.phase || next.pending != prior.pending
            || !next.frontier.is_empty() || next.events != prior.events || next.gaps != prior.gaps || next.debts != prior.debts
            || next.seen != prior.seen || next.transitions != prior.transitions || next.unconfirmed != prior.unconfirmed
            || next.closure != prior.closure || next.conflict != prior.conflict
            || update.applied.request.is_some() || !update.applied.history.is_empty() || !update.applied.abandoned.is_empty()
            || !update.applied.delivery.is_empty() || !update.applied.enqueue.is_empty() || !update.applied.discard.is_empty()
            || update.applied.retain_transition.is_some() || update.applied.retire_transition.is_some()
            || !matches!(&update.applied.secrets, SecretChange::Replace(raw)
                if group::scoped::borrowed_recovered_snapshot(raw).is_ok_and(|value| value.is_some()))
        { return Err(Error::Conflict); }
        let mut channel = self.channel_state(room)?.ok_or(Error::OwnerMismatch)?;
        if !channel.intents.is_empty() { return Err(Error::Conflict); }
        channel.membership = membership;
        channel.cursors.retain(|cursor| next.roster.iter().any(|row| row.data.id == cursor.reader_leaf));
        if update.channel.state.as_ref() != Some(&channel) || &update.channel.epochs[..] != [ChannelEpoch::new(next.head)]
            || update.channel.windows.is_some() || update.channel.reaction.is_some()
        { return Err(Error::Conflict); }
        self.group_check_with_creator_replacement(&update.applied, true)?;
        self.check_channel_apply(&update.applied, &update.channel)?;
        let receipt_until = update.wall.checked_add(group::DELIVERY_TTL).ok_or(Error::Bound("room resume receipt expiration"))?;
        Ok(Some(HolderResumeReceipt { scope: update.scope, envelope: *envelope, receipt: update.receipt.clone(),
            installed: update.wall, receipt_until }))
    }

    pub(in crate::vault::indexed_dialog) fn check_apply_holder_resume(&mut self, update: &ApplyReaderResumeAtHolder) -> Result<()> {
        self.holder_resume_effect(update).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn apply_holder_resume(&mut self, update: ApplyReaderResumeAtHolder) -> Result<()> {
        let Some(result) = self.holder_resume_effect(&update)? else { return Ok(()); };
        let name = update.applied.record.id();
        let request = &result.envelope.offer.request.data;
        let raw = runtime2::packed(&result, HOLDER_CAP)?;
        self.put(receipt_key(name, request.old_reader)?, &raw, 0, true)?;
        self.apply_channel_with_retained_boundary(*update.applied, *update.channel, Some(request.parent))?;
        self.clear_pending_resume_broker(name)?;
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(update.wall);
        self.save_account(&profile)
    }
}

impl RuntimeRepository {
    pub fn room_resume_holder_receipt(&self, room: Id, old_reader: Id) -> Result<Option<HolderResumeReceipt>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.resume_holder_receipt(room, old_reader))
    }
}
