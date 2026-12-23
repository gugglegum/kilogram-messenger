//! Draft compound activation for the clean candidate. Workflow observations,
//! retained Welcome and actual install are different transactions.
use super::*;

const MEMBER_RESULT: &[u8] = b"vault room lost ordinary member local install/v1";
const MEMBER_RESULT_CAP: usize = group::MAX_CONTROL + 4096;
pub(in crate::vault::indexed_dialog) const LOST_MEMBER_ACTIVATE_OPERATION_LIMIT: usize = group::SNAPSHOT_LIMIT + 3 * MEMBER_RESULT_CAP;

#[derive(Clone, Serialize, Deserialize)]
pub struct ActiveLostMember {
    pub scope: RecoveryScope,
    pub decision: group::Signed<group::Transition>,
    pub receipt: group::Signed<recovery::LostMemberActivated>,
    pub readback: kilogram_protocol::recovery_route_v1::ReadKey,
    pub acknowledged: bool,
}

#[derive(Clone, Serialize)]
pub struct ActivateLostMember {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub decision: group::Signed<group::Transition>,
    pub receipt: group::Signed<recovery::LostMemberActivated>,
    pub group: Box<Apply>,
    pub channel: Option<Box<ChannelApply>>,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn check_apply_lost_member(&mut self, work: &ActivateLostMember) -> Result<Option<ActiveLostMember>> {
        use kilogram_protocol::channels_v1 as wire;

        let RecoveryScope::Room { room, leaf, revision } = work.scope else { return Err(Error::OwnerMismatch); };
        let key = retained_key(room, MEMBER_RESULT)?;
        if let Some(raw) = self.get(key)? {
            let known: ActiveLostMember = runtime2::unpack(&raw, MEMBER_RESULT_CAP)?;
            return if known.scope == work.scope && known.decision == work.decision { Ok(None) } else { Err(Error::Conflict) };
        }
        let settings = self.read_recovery_settings()?;
        if settings.generation != work.settings_generation || !settings.allows(work.scope)
            || work.wall < self.account_profile()?.wall_high_water || self.group_record(room)?.is_some()
        {
            return Err(Error::PolicyRejected("room member activation no longer current"));
        }
        let (retained, position, _) = self.restored_room_member(work.scope)?.ok_or(Error::OwnerMismatch)?;
        let saved = self.read_lost_member_confirmation(work.scope)?.ok_or(Error::OwnerMismatch)?;
        let candidate = self.read_lost_member_candidate(work.scope)?.ok_or(Error::OwnerMismatch)?;
        let transition = &work.decision.data;
        let group::Change::RecoveredMember { proof } = &transition.change else { return Err(Error::Conflict); };
        let old_policy = position.policy();
        let kind = if retained.channel { wire::Kind::Channel } else { wire::Kind::Group };
        if retained.leaf != Some(leaf) || retained.room != room || old_policy.data.revision != revision
            || &proof.policy != old_policy || &proof.receipts[..] != position.receipts()
            || proof.prior_creator != candidate.prior_creator || proof.member.candidate != candidate.proposal
            || proof.member.checkpoint != candidate.checkpoint || proof.member.issuer_stage != saved.stage.issuer_stage
            || proof.member.member_stage != saved.confirmed || &transition.commit[..] != &saved.stage.commit[..]
            || transition.group != room || proof.member.checkpoint.data.old_member.leaf != leaf
        {
            return Err(Error::Conflict);
        }
        let policy = proof.checked_policy().map_err(|_| Error::Conflict)?;
        let (_, issuer) = policy.check_lost_member_checkpoint(&proof.member.checkpoint, proof.prior_creator.as_ref())
            .map_err(|_| Error::Conflict)?;
        work.decision.verify(issuer.device, kind.transition(), group::MAX_CONTROL).map_err(|_| Error::Conflict)?;
        proof.verify(retained.genesis_digest, kind, issuer, transition).map_err(|_| Error::Conflict)?;

        policy.check_scoped_opening(&saved.origin, kind, retained.genesis_digest)
            .map_err(|_| Error::Conflict)?;
        let origin = RoomOrigin::from(saved.origin.clone());
        let previous_creator = origin.first_known_creator();
        let next = &work.group.record;
        let mut creator_history = CreatorHistory::default();
        if let Some(prior) = proof.prior_creator.as_ref() {
            let checked_prior = policy.check_creator_successor(&prior.intent, &prior.proof, old_policy.data.head,
                old_policy.data.roster, prior.intent.data.key_package).map_err(|_| Error::Conflict)?;
            let decision = checked_prior.check_decision(&prior.holder_stage.data, &prior.decision).map_err(|_| Error::Conflict)?;
            creator_history.append(previous_creator, next.head, CreatorReplacement {
                parent: old_policy.data.head, child: prior.holder_stage.data.head,
                before: previous_creator, after: issuer, decision,
            })?;
        }
        if next.origin != origin || next.creator_history != creator_history || next.creator() != issuer
            || next.head != transition.head || next.roster != transition.roster
            || next.local.as_ref() != Some(proof.member.candidate.leaf.leaf())
            || next.phase != Phase::Active || next.pending.is_some() || !next.frontier.is_empty()
            || !next.events.is_empty() || !next.gaps.is_empty() || !next.debts.is_empty()
            || !next.seen.is_empty() || !next.transitions.is_empty() || next.closure.is_some()
            || next.conflict.is_some() || next.unconfirmed != 0 || work.group.before.is_some()
            || !work.group.history.is_empty() || !work.group.abandoned.is_empty() || work.group.request.is_some()
            || !work.group.delivery.is_empty() || !work.group.discard.is_empty() || !work.group.enqueue.is_empty()
            || work.group.retain_transition.is_some() || work.group.retire_transition.is_some()
            || !matches!(&work.group.secrets, SecretChange::Replace(raw)
                if group::scoped::borrowed_recovered_snapshot(raw).is_ok_and(|value| value.is_some_and(|snapshot|
                    snapshot.mls == saved.provider().as_slice())))
        {
            return Err(Error::Conflict);
        }
        if let Some(channel) = work.channel.as_ref() {
            let digest = group::digest(b"channels/1/decision", &group::encode(
                &group::Decision::Commit(work.decision.clone()), group::MAX_CONTROL).map_err(|_| Error::Conflict)?);
            let state = ChannelState { membership: digest, cursors: Default::default(), intents: Default::default(), skipped: 0 };
            if kind != wire::Kind::Channel || channel.state.as_ref() != Some(&state)
                || &channel.epochs[..] != [ChannelEpoch::new(next.head)] || channel.windows.is_some() || channel.reaction.is_some()
            {
                return Err(Error::Conflict);
            }
            self.check_channel_apply(&work.group, channel)?;
        } else if kind != wire::Kind::Group {
            return Err(Error::Conflict);
        }
        self.group_check_with_creator_replacement(&work.group, true)?;
        proof.member.check_activation_receipt(&work.decision, &work.receipt).map_err(|_| Error::Conflict)?;
        Ok(Some(ActiveLostMember { scope: work.scope, decision: work.decision.clone(), receipt: work.receipt.clone(),
            readback: saved.stage.issuer_readback.clone(), acknowledged: false }))
    }

    pub(in crate::vault::indexed_dialog) fn check_activate_lost_member(&mut self, work: &ActivateLostMember) -> Result<()> {
        self.check_apply_lost_member(work).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn activate_lost_member(&mut self, work: ActivateLostMember) -> Result<()> {
        let Some(result) = self.check_apply_lost_member(&work)? else { return Ok(()); };
        self.remove_lost_member_confirmation(work.scope)?;
        self.remove_lost_member_candidate(work.scope)?;
        self.remove_lost_member_keys(work.scope)?;
        self.save_active_lost_member(&result)?;
        if let Some(channel) = work.channel { self.apply_channel(*work.group, *channel)?; }
        else { self.group_apply(*work.group)?; }
        let mut account = self.account_profile()?;
        account.wall_high_water = account.wall_high_water.max(work.wall);
        self.save_account(&account)
    }
}

impl<'a, N, V> Work<'a, N, V>
where N: ReadableTable<&'static [u8], &'static [u8]>,
      V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_active_lost_member(&mut self, scope: RecoveryScope) -> Result<Option<ActiveLostMember>> {
        let RecoveryScope::Room { room, .. } = scope else { return Ok(None); };
        let known: Option<ActiveLostMember> = self.get(retained_key(room, MEMBER_RESULT)?)?
            .map(|raw| runtime2::unpack(&raw, MEMBER_RESULT_CAP)).transpose()?;
        Ok(known.filter(|value| value.scope == scope))
    }

    pub(super) fn save_active_lost_member(&mut self, value: &ActiveLostMember) -> Result<()> {
        let room = value.decision.data.group;
        let raw = Zeroizing::new(runtime2::packed(value, MEMBER_RESULT_CAP)?);
        self.put(retained_key(room, MEMBER_RESULT)?, &raw, (MEMBER_RESULT_CAP - raw.len()) as u64, true)
    }
}

impl RuntimeRepository {
    pub fn room_lost_member_active_result(&self, scope: RecoveryScope) -> Result<Option<ActiveLostMember>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| work.read_active_lost_member(scope))
    }
}
