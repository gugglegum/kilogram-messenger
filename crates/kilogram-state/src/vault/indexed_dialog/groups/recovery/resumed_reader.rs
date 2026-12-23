//! A separately approved reader leaf replaces an unreachable MLS parent.
//! The old prefix is kept as actually observed. No old receipt is synthesized.
use super::*;

const RESUMED_READER: &[u8] = b"vault room resumed reader/v1";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResumeBoundary {
    pub request: group::RequestId,
    pub previous: group::Head,
    pub last_saved: Option<Position>,
    pub child: group::Head,
    pub version: Id,
}

#[derive(Clone, Serialize)]
pub struct ApplyResumedReader {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub current_revision: u64,
    pub wall: u64,
    pub replacement: recovery::SuccessorLeafProof,
    pub cutover: recovery::ConfirmedCreatorLeaf,
    pub checkpoints: [group::Signed<recovery::ResumeCheckpoint>; 2],
    pub selected: recovery::ResumeReader,
    pub votes: [group::Signed<recovery::ResumeReader>; 3],
    pub resumed: recovery::ResumeReaderStage,
    pub confirmations: [group::Signed<recovery::ResumeReaderStage>; 3],
    pub committed: group::Signed<recovery::ResumeCommitted>,
    pub package: group::Limited<u8, { group::MAX_CONTROL }>,
    pub commit: group::Limited<u8, { group::MAX_CONTROL }>,
    pub welcome: group::Limited<u8, { group::MAX_CONTROL }>,
    pub group: Box<Apply>,
    pub channel: Box<ChannelApply>,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn resumed_reader_boundary(&mut self, room: Id) -> Result<Option<ResumeBoundary>> {
        self.get(retained_key(room, RESUMED_READER)?)?
            .map(|raw| runtime2::unpack(&raw, META_CAP)).transpose()
    }

    fn resume_reader_effect(&mut self, update: &ApplyResumedReader) -> Result<Option<ResumeBoundary>> {
        let RecoveryScope::Room { room, leaf, revision } = update.scope else { return Err(Error::OwnerMismatch); };
        let current = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let selected = &update.selected;
        let next = &update.group.record;
        let version = group::digest(b"kg/room-recovery/exact-resume-receipt/v1", &encode(&update.committed)?);
        if let Some(known) = self.resumed_reader_boundary(room)? {
            if known.request == selected.request && known.version == version && known.child == current.head {
                return Ok(None);
            }
            return Err(Error::PolicyRejected("an earlier reader resumption is retained"));
        }
        let settings = self.read_recovery_settings()?;
        let reserved = self.read_reader_resume_candidate(room)?.ok_or(Error::OwnerMismatch)?;
        if reserved.offer.request != update.votes[2] || reserved.offer.successor != update.replacement
            || reserved.offer.package != update.package || reserved.checkpoints != update.checkpoints
        { return Err(Error::Conflict); }
        let old_policy = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        let old = &old_policy.policy.data;
        let staged = self.room_observed_reader_decision(room)?.ok_or(Error::OwnerMismatch)?;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || current.kind()? != kilogram_protocol::channels_v1::Kind::Channel || current.phase != Phase::Active
            || current.revision != update.current_revision || current.conflict.is_some()
            || current.head != selected.recorded_head
            || current.head.epoch >= update.checkpoints[0].data.replay_from.epoch
            || selected.room != room || selected.old_reader != leaf || old.revision != revision
            || staged.proof != update.cutover || settings.generation != update.settings_generation || !settings.allows(update.scope)
            || update.wall < self.account_profile()?.wall_high_water || update.package.is_empty()
        { return Err(Error::PolicyRejected("same retained reader scope and checkpoint required")); }
        if let Some(boundary) = self.room_reader_boundary(room)? {
            if boundary.request != update.cutover.intent.data.request
                || boundary.decision != selected.prior_decision
                || boundary.child != update.cutover.holder_stage.data.head
                || boundary.child.epoch > current.head.epoch
                || (boundary.child.epoch == current.head.epoch && boundary.child != current.head)
            {
                return Err(Error::Conflict);
            }
        }
        self.exact_reader_resume_capture(update.scope, &current, &reserved)?;
        let checked = recovery::Policy::verify(&old_policy.policy, &old_policy.receipts, &old.members, old.creator, old.roster)
            .map_err(|_| Error::Conflict)?;
        let exact_reader = checked.exact_member(leaf).map_err(|_| Error::Conflict)?;
        let own = current.local.as_ref().filter(|row| current.roster.contains(row)).ok_or(Error::OwnerMismatch)?;
        if own.data.id != leaf || own.data.peer.device != exact_reader.device || own.data.peer.certificate != exact_reader.floor.digest
            || &own.data.peer.account != exact_reader.floor.authority.as_bytes()
        { return Err(Error::Conflict); }
        let epoch = self.channel_epoch(room, current.head)?;
        // A known ordinary divergence cannot be replaced by a checkpoint
        // which doesn't prove its exact ancestry. This first path holds.
        if epoch.prefix.is_some() || epoch.waiting_decision.is_some() || selected.known_gap_digest.is_some() {
            return Err(Error::PolicyRejected("known channel decision must be reconciled first"));
        }
        let last = epoch.positions.last().map(|row| recovery::ReaderPosition {
            epoch: current.head.epoch, height: row.sequence, event: row.event,
        });
        if last != selected.recorded_cursor { return Err(Error::Conflict); }
        let package = group::digest(b"kg/room-recovery/key-package/v1", &update.package);
        let authorized = checked.check_resume_reader(&update.cutover, selected.prior_decision, selected,
            update.votes.each_ref(), &update.replacement, selected.parent, update.checkpoints.each_ref(), package)
            .map_err(|_| Error::Conflict)?;
        let before = &update.checkpoints[0].data.roster;
        authorized.check_material(&update.resumed, before, &next.roster, &update.replacement, &update.commit, &update.welcome)
            .map_err(|_| Error::Conflict)?;
        let membership = authorized.check_stage(&update.resumed, update.confirmations.each_ref()).map_err(|_| Error::Conflict)?;
        authorized.check_committed(&update.resumed, membership, &update.committed).map_err(|_| Error::Conflict)?;
        let predecessor = update.cutover.intent.data.parent;
        let creator = update.cutover.proof.leaf().data.peer;
        let mut roles = current.creator_history.clone();
        let switched = update.cutover.holder_stage.data.head;
        if let Some(known) = roles.transition_to(switched) {
            if known.parent != predecessor || known.after != creator || known.decision != selected.prior_decision
                || current.creator() != creator
            { return Err(Error::Conflict); }
        } else {
            if current.head.epoch >= switched.epoch || current.creator() == creator { return Err(Error::Conflict); }
            roles.append(current.origin.first_known_creator(), next.head, CreatorReplacement {
                parent: predecessor, child: switched, before: current.creator(),
                after: creator, decision: selected.prior_decision,
            })?;
        }
        if next.origin != current.origin || next.head != update.resumed.head || next.creator_history != roles
            || next.creator() != creator || next.local.as_ref() != Some(update.replacement.leaf())
            || next.phase != current.phase || next.pending != current.pending || next.events != current.events
            || next.gaps != current.gaps || next.seen != current.seen || next.debts != current.debts
            || next.transitions != current.transitions || !next.frontier.is_empty() || next.unconfirmed != current.unconfirmed
            || next.closure != current.closure || next.conflict != current.conflict
            || update.group.request.is_some() || !update.group.history.is_empty() || !update.group.abandoned.is_empty()
            || !update.group.delivery.is_empty() || !update.group.enqueue.is_empty() || !update.group.discard.is_empty()
            || update.group.retain_transition.is_some() || update.group.retire_transition.is_some()
            || !matches!(&update.group.secrets, SecretChange::Replace(raw)
                if group::scoped::borrowed_recovered_snapshot(raw).is_ok_and(|value| value.is_some()))
        { return Err(Error::Conflict); }
        let old_channel = self.channel_state(room)?.ok_or(Error::OwnerMismatch)?;
        let expected_channel = ChannelState { membership, cursors: Default::default(), intents: Default::default(), skipped: old_channel.skipped };
        if !old_channel.intents.is_empty() || update.channel.state.as_ref() != Some(&expected_channel)
            || &update.channel.epochs[..] != [ChannelEpoch::new(next.head)]
            || update.channel.windows.is_some() || update.channel.reaction.is_some()
        { return Err(Error::Conflict); }
        self.group_check_with_creator_replacement(&update.group, true)?;
        self.check_channel_apply(&update.group, &update.channel)?;
        Ok(Some(ResumeBoundary { request: selected.request, previous: current.head, child: next.head, version,
            last_saved: last.map(|point| Position { epoch: point.epoch, height: point.height, event: point.event }),
        }))
    }

    pub(in crate::vault::indexed_dialog) fn check_apply_resumed_reader(&mut self, update: &ApplyResumedReader) -> Result<()> {
        self.resume_reader_effect(update).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn apply_resumed_reader(&mut self, update: ApplyResumedReader) -> Result<()> {
        let Some(boundary) = self.resume_reader_effect(&update)? else { return Ok(()); };
        let wall = update.wall;
        let room = update.selected.room;
        let raw = runtime2::packed(&boundary, META_CAP)?;
        self.put(retained_key(room, RESUMED_READER)?, &raw, 0, true)?;
        self.apply_channel_with_retained_boundary(*update.group, *update.channel, Some(boundary.previous))?;
        self.clear_reader_resume_candidate(room)?;
        self.clear_observed_reader_resume_stage(room)?;
        self.clear_reader_resume_checkpoints(room)?;
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(wall);
        self.save_account(&profile)
    }
}

impl RuntimeRepository {
    pub fn resumed_reader_boundary(&self, room: Id) -> Result<Option<ResumeBoundary>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.resumed_reader_boundary(room))
    }
}
