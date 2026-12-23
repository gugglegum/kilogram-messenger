//! Continuing membership uses the old provider at the exact parent. A
//! channel reader explicitly accepts a cut if actual retained prefix is short.
use super::*;

#[derive(Clone, Serialize, Deserialize)]
pub struct ReaderEvidence {
    pub old_policy: RecoveryPolicyProof,
    pub result: recovery::ConfirmedCreatorLeaf,
    pub commit: group::Limited<u8, { group::MAX_CONTROL }>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ReaderGap {
    pub current: recovery::Cut,
    pub successor: group::Signed<recovery::Cut>,
    pub holder: group::Signed<recovery::Cut>,
    pub own: group::Signed<recovery::Cut>,
}

#[derive(Clone, Serialize)]
pub struct ApplyContinuingReader {
    pub current_revision: u64,
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub evidence: ReaderEvidence,
    pub accepted_gap: Option<ReaderGap>,
    pub group: Box<Apply>,
    pub channel: Option<Box<ChannelApply>>,
}

impl ReaderEvidence {
    fn verify(
        &self,
        before: &Record,
        current: &RecoveryPolicyProof,
    ) -> Result<(recovery::CheckedIntent, Id)> {
        let pending = &self.result.intent.data;
        let roster = roster_digest(before)?;
        if self.old_policy.policy != current.policy
            || self.old_policy.receipts != current.receipts
            || before.head != pending.parent
            || pending.roster != roster
        {
            return Err(Error::Conflict);
        }
        let policy = current.validate(before, roster)?;
        let checked = policy
            .check_creator_successor(
                &self.result.intent,
                &self.result.proof,
                before.head,
                roster,
                pending.key_package,
            )
            .map_err(|_| Error::Conflict)?;
        let stage = &self.result.holder_stage.data;
        checked
            .check_stage(&self.result.holder_stage, &self.result.candidate_stage)
            .map_err(|_| Error::Conflict)?;
        let id = checked
            .check_decision(stage, &self.result.decision)
            .map_err(|_| Error::Conflict)?;
        if stage.commit != group::digest(b"kg/room-recovery/commit/v1", &self.commit) {
            return Err(Error::Conflict);
        }
        Ok((checked, id))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn check_reader_channel_boundary(
        &mut self,
        before: &Record,
        checked: &recovery::CheckedIntent,
        evidence: &ReaderEvidence,
        gap: Option<&ReaderGap>,
    ) -> Result<()> {
        if before.kind()? != kilogram_protocol::channels_v1::Kind::Channel {
            return if gap.is_none() {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        let epoch = self.channel_epoch(before.id(), before.head)?;
        let decision = checked.check_decision(&evidence.result.holder_stage.data, &evidence.result.decision)
            .map_err(|_| Error::Conflict)?;
        let disposition = epoch.recovery_prefix(decision);
        if disposition == RecoveryPrefix::ConflictingDecision { return Err(Error::Conflict); }
        let local = before.local.as_ref().ok_or(Error::OwnerMismatch)?;
        if let Some(gap) = gap {
            let expected = epoch
                .positions
                .last()
                .map(|position| recovery::ReaderPosition {
                    epoch: before.head.epoch,
                    height: position.sequence,
                    event: position.event,
                });
            let known_gap_digest = epoch
                .prefix
                .as_ref()
                .map(|prefix| {
                    encode(prefix)
                        .map(|raw| group::digest(b"kg/room-recovery/known-prefix/v1", &raw))
                })
                .transpose()?;
            if gap.current.reader != local.data.id
                || gap.current.cursor != expected
                || gap.current.known_gap_digest != known_gap_digest
            {
                return Err(Error::Conflict);
            }
            checked
                .check_cut(
                    &gap.successor,
                    &gap.holder,
                    &gap.own,
                    &gap.current,
                    &evidence.result.decision,
                )
                .map_err(|_| Error::Conflict)?;
        } else if disposition != RecoveryPrefix::Complete {
            return Err(Error::PolicyRejected("current channel prefix not confirmed"));
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn check_apply_continuing_reader(&mut self, work: &ApplyContinuingReader) -> Result<bool> {
        let RecoveryScope::Room { room, leaf, revision } = work.scope else { return Err(Error::OwnerMismatch); };
        let settings = self.read_recovery_settings()?;
        if settings.generation != work.settings_generation || !settings.allows(work.scope)
            || work.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("continuing room permission changed"));
        }
        let previous = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        if let Some(known) = self.room_reader_boundary(room)? {
            let result = &work.evidence.result;
            let decision = group::digest(b"room-recovery/1/decision", &encode(&result.decision)?);
            if known.request == result.intent.data.request && known.decision == decision && known.child == previous.head {
                return Ok(false);
            }
            return Err(Error::PolicyRejected("another reader boundary is retained"));
        }
        let pinned = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        if previous.revision != work.current_revision || previous.phase != Phase::Active
            || pinned.policy.data.revision != revision || leaf == pinned.policy.data.creator || leaf == pinned.policy.data.holder
            || !previous.local.as_ref().is_some_and(|own| own.data.id == leaf && previous.roster.contains(own))
        {
            return Err(Error::Conflict);
        }
        let (checked, decision) = work.evidence.verify(&previous, &pinned)?;
        self.check_reader_channel_boundary(&previous, &checked, &work.evidence, work.accepted_gap.as_ref())?;
        let result = &work.evidence.result;
        let next = &work.group.record;
        let replacement = result.proof.leaf();
        let expected = previous.roster.iter().map(|member| {
            if member.data.id == result.intent.data.old_leaf { replacement } else { member }
        });
        let mut history = previous.creator_history.clone();
        history.append(previous.origin.first_known_creator(), next.head, CreatorReplacement {
            parent: previous.head, child: result.holder_stage.data.head, before: previous.creator(),
            after: replacement.data.peer, decision,
        })?;
        if next.origin != previous.origin || next.head != result.holder_stage.data.head
            || !next.roster.iter().eq(expected) || next.creator_history != history || next.local != previous.local
            || next.phase != previous.phase || next.pending != previous.pending || !next.frontier.is_empty()
            || next.events != previous.events || next.gaps != previous.gaps || next.seen != previous.seen
            || next.debts != previous.debts || next.transitions != previous.transitions || next.unconfirmed != previous.unconfirmed
            || next.closure != previous.closure || next.conflict != previous.conflict || work.group.request.is_some()
            || !work.group.history.is_empty() || !work.group.abandoned.is_empty() || !work.group.delivery.is_empty()
            || !work.group.enqueue.is_empty() || !work.group.discard.is_empty()
            || work.group.retain_transition.is_some() || work.group.retire_transition.is_some()
            || !matches!(&work.group.secrets, SecretChange::Replace(raw)
                if group::scoped::borrowed_recovered_snapshot(raw).is_ok_and(|value| value.is_some()))
            || work.channel.is_some() != (previous.kind()? == kilogram_protocol::channels_v1::Kind::Channel)
        {
            return Err(Error::Conflict);
        }
        self.group_check_with_creator_replacement(&work.group, true)?;
        if let Some(channel) = &work.channel {
            self.check_channel_apply(&work.group, channel)?;
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn apply_continuing_reader(&mut self, work: ApplyContinuingReader) -> Result<()> {
        if !self.check_apply_continuing_reader(&work)? { return Ok(()); }
        let room = work.group.record.id();
        let result = &work.evidence.result;
        let decision = group::digest(b"room-recovery/1/decision", &encode(&result.decision)?);
        self.save_reader_boundary(room, ReaderBoundary { request: result.intent.data.request, decision,
            previous: result.intent.data.parent, child: result.holder_stage.data.head, cut: work.accepted_gap })?;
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
