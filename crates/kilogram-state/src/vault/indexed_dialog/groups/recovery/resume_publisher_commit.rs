//! This is the only publisher-side transaction that may expose the new
//! reader to ordinary room delivery. All predecessor debt remains evidence.
use super::*;

const PUBLISHED_READER: &[u8] = b"vault room resume publisher committed/v1";
const PUBLISHED_CAP: usize = group::MAX_CONTROL * 3 + 48 * 1024;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CommittedReaderAtPublisher {
    pub envelope: recovery::ResumeStageEnvelope,
    pub confirmations: [group::Signed<recovery::ResumeReaderStage>; 3],
    pub membership: Id,
}

#[derive(Clone, Serialize)]
pub struct CommitReaderResumeAtPublisher {
    pub scope: RecoveryScope,
    pub reader: Id,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub displayed: Id,
    pub confirmations: [group::Signed<recovery::ResumeReaderStage>; 3],
    pub applied: Box<Apply>,
    pub channel: Box<ChannelApply>,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn committed_resume_for_room(&mut self, room: Id, reader: Id) -> Result<Option<CommittedReaderAtPublisher>> {
        self.get(publisher_resume_result_key(room, reader)?)?
            .map(|raw| runtime2::unpack(&raw, PUBLISHED_CAP)).transpose()
    }

    fn publisher_resume_effect(&mut self, update: &CommitReaderResumeAtPublisher) -> Result<Option<CommittedReaderAtPublisher>> {
        let RecoveryScope::Room { room, .. } = update.scope else { return Err(Error::OwnerMismatch); };
        if let Some(known) = self.committed_resume_for_room(room, update.reader)? {
            if known.envelope.display().map_err(|_| Error::Conflict)? == update.displayed
                && known.confirmations == update.confirmations
            { return Ok(None); }
            return Err(Error::Conflict);
        }
        let record = self.resume_current_record(update.scope, update.settings_generation, update.expected_revision, update.wall)?;
        let current = self.resume_current_publisher(update.scope, record)?;
        if current.role != recovery::ResumeRoomRole::Publisher { return Err(Error::OwnerMismatch); }
        let saved = self.publisher_resume_stage(room)?.ok_or(Error::OwnerMismatch)?;
        let next = &update.applied.record;
        let previous = &current.record;
        let stage = &saved.envelope.publisher_stage;
        let predecessor = self.get(key(Namespace::GroupSecrets, room)?)?.map(Zeroizing::new).ok_or(Error::OwnerMismatch)?;
        if saved.envelope.display().map_err(|_| Error::Conflict)? != update.displayed
            || saved.envelope.offer.request.data.old_reader != update.reader
            || saved.envelope.checkpoints[0].data.parent != previous.head
            || saved.envelope.checkpoints[0].data.roster != previous.roster
            || saved.envelope.publisher_stage != update.confirmations[0]
            || group::digest(b"kg/room-recovery/staged-provider/v1", &predecessor) != saved.predecessor
            || !(stage.data.offered..stage.data.expires).contains(&update.wall)
        { return Err(Error::Conflict); }
        let proof = saved.envelope.checked(&current.policy, &current.cutover).map_err(|_| Error::Conflict)?;
        let membership = proof.check_stage(&stage.data, update.confirmations.each_ref()).map_err(|_| Error::Conflict)?;
        if next.origin != previous.origin || next.creator_history != previous.creator_history
            || next.head != stage.data.head || next.roster != saved.envelope.after
            || next.local != previous.local || next.phase != previous.phase || next.pending != previous.pending
            || !next.frontier.is_empty() || next.events != previous.events || next.gaps != previous.gaps
            || next.debts != previous.debts || next.seen != previous.seen || next.transitions != previous.transitions
            || next.closure != previous.closure || next.conflict != previous.conflict || next.unconfirmed != previous.unconfirmed
            || update.applied.request.is_some() || !update.applied.history.is_empty() || !update.applied.abandoned.is_empty()
            || !update.applied.delivery.is_empty() || !update.applied.enqueue.is_empty() || !update.applied.discard.is_empty()
            || update.applied.retain_transition.is_some() || update.applied.retire_transition.is_some()
            || !matches!(&update.applied.secrets, SecretChange::Replace(raw)
                if group::scoped::borrowed_recovered_snapshot(raw).is_ok_and(|value|
                    value.is_some_and(|snapshot| snapshot.mls == saved.provider().as_slice())))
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
        Ok(Some(CommittedReaderAtPublisher { envelope: saved.envelope.clone(), confirmations: update.confirmations.clone(), membership }))
    }

    pub(in crate::vault::indexed_dialog) fn check_commit_resume_publisher(&mut self, update: &CommitReaderResumeAtPublisher) -> Result<()> {
        self.publisher_resume_effect(update).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn commit_resume_publisher(&mut self, update: CommitReaderResumeAtPublisher) -> Result<()> {
        let Some(result) = self.publisher_resume_effect(&update)? else { return Ok(()); };
        let id = update.applied.record.id();
        let previous = result.envelope.checkpoints[0].data.parent;
        let receipt = runtime2::packed(&result, PUBLISHED_CAP)?;
        self.put(publisher_resume_result_key(id, update.reader)?, &receipt, 0, true)?;
        self.apply_channel_with_retained_boundary(*update.applied, *update.channel, Some(previous))?;
        self.clear_pending_resume_publisher(id)?;
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(update.wall);
        self.save_account(&profile)
    }
}

fn publisher_resume_result_key(room: Id, reader: Id) -> Result<Key> {
    let subject = group::digest(PUBLISHED_READER, &encode(&(room, reader))?);
    retained_key(room, &subject)
}

impl RuntimeRepository {
    pub fn committed_reader_at_publisher(&self, room: Id, previous_leaf: Id) -> Result<Option<CommittedReaderAtPublisher>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.committed_resume_for_room(room, previous_leaf))
    }

    fn find_resume_reader(&self, room: Id, predicate: impl Fn(&recovery::ResumeStageEnvelope) -> bool) -> Result<Option<Id>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| {
            if let Some(stage) = work.publisher_resume_stage(room)? && predicate(&stage.envelope) {
                return Ok(Some(stage.envelope.offer.request.data.old_reader));
            }
            let Some(active) = work.active_creator_continuation(room)? else { return Ok(None); };
            for candidate in &*active.prior.policy.data.members {
                if let Some(installed) = work.committed_resume_for_room(room, candidate.leaf)? && predicate(&installed.envelope) {
                    return Ok(Some(candidate.leaf));
                }
            }
            Ok(None)
        })
    }

    pub fn resume_reader_for_stage(&self, room: Id, intent: Id) -> Result<Option<Id>> {
        self.find_resume_reader(room, |stage| stage.publisher_stage.data.intent == intent)
    }

    pub fn resume_reader_for_request(&self, room: Id, request: group::RequestId) -> Result<Option<Id>> {
        self.find_resume_reader(room, |stage| stage.offer.request.data.request == request)
    }
}
