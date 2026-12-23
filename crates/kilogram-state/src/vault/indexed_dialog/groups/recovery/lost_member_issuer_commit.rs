//! Commit one already staged replacement and retain exact readback.
//! The caller advances only the chosen detached MLS provider.
use super::{lost_member_direction::LostMemberIssuerDirection, *};
use zeroize::Zeroizing;

const ISSUER_RESULT: &[u8] = b"vault room lost ordinary member result/v1";
const RESULT_CAP: usize = 4 * group::MAX_CONTROL + 16 * 1024;
pub(in crate::vault::indexed_dialog) const LOST_MEMBER_COMMIT_OPERATION_LIMIT: usize = group::SNAPSHOT_LIMIT + RESULT_CAP * 2;

#[derive(Clone, Serialize, Deserialize)]
pub struct CommittedLostMember {
    pub proof: recovery::LostMemberCommitProof,
    pub subject: Id,
    pub scope: RecoveryScope,
    pub direction: LostMemberIssuerDirection,
    pub transition: group::Signed<group::Transition>,
    pub acknowledged: Option<group::Signed<recovery::LostMemberActivated>>,
}

#[derive(Clone, Serialize)]
pub struct CommitLostMemberIssuer {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub displayed: Id,
    pub confirmation: group::Signed<recovery::LostMemberStage>,
    pub receipt: group::Signed<recovery::LostMemberInstalled>,
    pub group: Box<Apply>,
    pub channel: Option<Box<ChannelApply>>,
}

fn lost_member_result_key(room: Id, member: Id) -> Result<Key> {
    let subject = group::digest(ISSUER_RESULT, &encode(&(room, member))?);
    retained_key(room, &subject)
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_lost_member_result(&mut self, room: Id, member: Id) -> Result<Option<CommittedLostMember>> {
        self.get(lost_member_result_key(room, member)?)?
            .map(|raw| runtime2::unpack(&raw, RESULT_CAP))
            .transpose()
    }

    fn lost_member_issuer_commit(&mut self, command: &CommitLostMemberIssuer) -> Result<Option<CommittedLostMember>> {
        let RecoveryScope::Room { room, leaf, revision } = command.scope else { return Err(Error::OwnerMismatch); };
        let pending = self.lost_member_issuer_stage(room)?;
        let current = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let policy = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        let body = &policy.policy.data;
        if body.creator != leaf || body.revision != revision { return Err(Error::OwnerMismatch); }
        for candidate in body.members.iter().filter(|candidate| candidate.leaf != leaf) {
            if let Some(known) = self.read_lost_member_result(room, candidate.floor.scope.incarnation)?
                && known.proof.installed.data.request == command.receipt.data.request
            {
                if known.proof.installed == command.receipt && known.proof.member_stage == command.confirmation
                    && known.subject == command.displayed && command.group.record.head == known.proof.issuer_stage.data.child
                {
                    return Ok(None);
                }
                return Err(Error::Conflict);
            }
        }
        let pending = pending.ok_or(Error::OwnerMismatch)?;
        let stage = &pending.staged;
        let settings = self.read_recovery_settings()?;
        if settings.generation != command.settings_generation || !settings.allows(command.scope)
            || command.wall < self.account_profile()?.wall_high_water
            || current.phase != Phase::Active || current.conflict.is_some() || current.closure.is_some()
            || current.pending.is_some() || current.revision != command.expected_revision
            || current.local.as_ref().is_none_or(|own| own.data.id != leaf || own.data.peer != current.creator()
                || !current.roster.contains(own))
            || stage.checkpoint.data.head != current.head || stage.checkpoint.data.roster != current.roster
            || stage.display().map_err(|_| Error::Conflict)? != command.displayed
            || self.room_provider_stamp(room)? != pending.provider_stamp
            || !(stage.issuer_stage.data.confirmed_at..stage.issuer_stage.data.expires).contains(&command.wall)
        {
            return Err(Error::Conflict);
        }
        let validated = policy.validate(&current, roster_digest(&current)?)?;
        let checked = stage.checked(&validated, None).map_err(|_| Error::Conflict)?;
        let digest = checked.check_confirmed(&stage.issuer_stage, &command.confirmation, &stage.after, &stage.commit, &stage.welcome)
            .map_err(|_| Error::Conflict)?;
        checked.check_installed(&command.receipt, &stage.issuer_stage.data, digest).map_err(|_| Error::Conflict)?;

        let previous = stage.candidate.intent.data.previous;
        if let Some(known) = self.read_lost_member_result(room, previous.floor.scope.incarnation)?
            && (known.proof.candidate.intent.data.replacement != previous
                || known.proof.checkpoint.data.revision >= stage.checkpoint.data.revision
                || known.proof.issuer_stage.data.child.epoch > stage.checkpoint.data.head.epoch)
        {
            return Err(Error::Conflict);
        }
        let next = &command.group.record;
        let exact_provider = pending.provider();
        if next.origin != current.origin || next.creator_history != current.creator_history
            || next.head != stage.issuer_stage.data.child || next.roster != stage.after || next.local != current.local
            || next.phase != current.phase || next.pending != current.pending || !next.frontier.is_empty()
            || next.events != current.events
            || next.closure != current.closure || next.conflict != current.conflict || next.unconfirmed != current.unconfirmed
            || command.group.request.is_some() || !command.group.history.is_empty()
            || !matches!(&command.group.secrets, SecretChange::Replace(raw)
                if group::scoped::borrowed_recovered_snapshot(raw).is_ok_and(|value|
                    value.is_some_and(|snapshot| snapshot.mls == exact_provider.as_slice())))
        {
            return Err(Error::Conflict);
        }
        let proof = recovery::LostMemberCommitProof {
            checkpoint: stage.checkpoint.clone(), candidate: stage.candidate.clone(), issuer_stage: stage.issuer_stage.clone(),
            member_stage: command.confirmation.clone(), installed: command.receipt.clone(), after: stage.after.clone(),
        };
        proof.verify_commit(&validated, None, &stage.commit).map_err(|_| Error::Conflict)?;

        // A joined survivor receives an ordinary retained transition and
        // needs exactly the same durable publication debt and replay rules as
        // a normal membership change. This guard must verify that plan before
        // enabling this operation in the account dispatch.
        let authorization = recovery::LostMemberTransition { policy: policy.policy.clone(),
            receipts: policy.receipts.clone(), prior_creator: None, member: proof.clone() };
        self.check_lost_member_transition_delta(&current, &command.group, &authorization, &stage.commit, command.wall)?;
        self.group_check_with_creator_replacement(&command.group, true)?;
        self.check_lost_member_channel_delta(&current, &command.group, command.channel.as_deref())?;
        if let Some(channel) = &command.channel {
            self.check_channel_apply(&command.group, channel)?;
        } else if current.kind()? == kilogram_protocol::channels_v1::Kind::Channel {
            return Err(Error::Conflict);
        }
        if self.pending_lost_member_result_location(room)?.is_some() {
            return Err(Error::PolicyRejected("room member result needs reconciliation"));
        }
        let transition = command.group.retain_transition.clone().ok_or(Error::Conflict)?;
        Ok(Some(CommittedLostMember { proof, subject: command.displayed, scope: command.scope,
            direction: pending.direction.clone(), transition, acknowledged: None }))
    }

    pub(in crate::vault::indexed_dialog) fn check_commit_lost_member_issuer(&mut self, command: &CommitLostMemberIssuer) -> Result<()> {
        self.lost_member_issuer_commit(command).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn commit_lost_member_issuer(&mut self, command: CommitLostMemberIssuer) -> Result<()> {
        let Some(result) = self.lost_member_issuer_commit(&command)? else { return Ok(()); };
        let room = result.proof.checkpoint.data.room;
        let member = result.proof.candidate.intent.data.previous.floor.scope.incarnation;
        self.remove_lost_member_issuer_stage(room)?;
        self.retain_lost_member_result_location(&result)?;
        self.save_lost_member_result(room, member, &result)?;
        if let Some(channel) = command.channel {
            self.apply_channel_with_retained_boundary(*command.group, *channel, Some(result.proof.checkpoint.data.head))?;
        } else {
            self.group_apply(*command.group)?;
        }
        let mut account = self.account_profile()?;
        account.wall_high_water = account.wall_high_water.max(command.wall);
        self.save_account(&account)
    }
}

impl<'a, N, V> Work<'a, N, V>
where N: ReadableTable<&'static [u8], &'static [u8]>,
      V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn save_lost_member_result(&mut self, room: Id, member: Id, result: &CommittedLostMember) -> Result<()> {
        let raw = Zeroizing::new(runtime2::packed(result, RESULT_CAP)?);
        self.put(lost_member_result_key(room, member)?, &raw, (RESULT_CAP - raw.len()) as u64, true)
    }
}

impl RuntimeRepository {
    pub fn room_lost_member_commit(&self, scope: RecoveryScope, previous: Id, request: group::RequestId)
        -> Result<Option<CommittedLostMember>>
    {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        self.read_groups(|work| {
            let pinned = work.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
            let prior = pinned.policy.data.members.iter().find(|row| row.leaf == previous).ok_or(Error::OwnerMismatch)?;
            let known = work.read_lost_member_result(room, prior.floor.scope.incarnation)?;
            Ok(known.filter(|value| value.scope == scope && value.proof.installed.data.request == request
                && value.proof.checkpoint.data.old_member.leaf == previous))
        })
    }
}

pub(super) const LOST_MEMBER_RESULT_RESERVE: u64 =
    (RESULT_CAP + group::MAX_CONTROL * 2 + 4096) as u64;
