//! The issuer keeps one current readback publication per room until the
//! exact new member proves activation. Durable committed results are retained.
use super::*;
use super::lost_member_issuer_commit::CommittedLostMember;

const ISSUER_PENDING: &[u8] = b"vault room lost ordinary member pending result/v1";
const PENDING_CAP: usize = 512;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct LostMemberResultLocation {
    pub scope: RecoveryScope,
    pub previous: Id,
    pub member: Id,
    pub request: group::RequestId,
    pub stage: Id,
}

#[derive(Clone, Serialize)]
pub struct AcknowledgeLostMemberActivation {
    pub scope: RecoveryScope,
    pub generation: u64,
    pub wall: u64,
    pub previous: Id,
    pub receipt: group::Signed<recovery::LostMemberActivated>,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn pending_lost_member_result_location(&mut self, room: Id)
        -> Result<Option<LostMemberResultLocation>>
    {
        self.get(retained_key(room, ISSUER_PENDING)?)?
            .map(|raw| runtime2::unpack(&raw, PENDING_CAP)).transpose()
    }

    pub(super) fn unsettled_lost_member_result(&mut self, current: &Record) -> Result<bool> {
        let Some(address) = self.pending_lost_member_result_location(current.id())? else { return Ok(false); };
        let result = self.read_lost_member_result(current.id(), address.member)?
            .ok_or(Error::Integrity("room member result pointer"))?;
        let child = result.proof.issuer_stage.data.child;
        if result.scope != address.scope || result.subject != address.stage
            || result.proof.installed.data.request != address.request
            || result.proof.checkpoint.data.old_member.leaf != address.previous
            || current.head.epoch < child.epoch || (current.head.epoch == child.epoch && current.head != child)
        {
            return Err(Error::Integrity("room member result pointer"));
        }
        Ok(result.acknowledged.is_none() && current.roster.contains(result.proof.candidate.leaf.leaf()))
    }

    pub(super) fn retire_lost_member_result_location(&mut self, current: &Record) -> Result<()> {
        if self.unsettled_lost_member_result(current)? {
            return Err(Error::PolicyRejected("room member result needs reconciliation"));
        }
        if self.pending_lost_member_result_location(current.id())?.is_some() {
            self.remove(retained_key(current.id(), ISSUER_PENDING)?)?;
        }
        Ok(())
    }

    pub(super) fn retain_lost_member_result_location(&mut self, result: &CommittedLostMember) -> Result<()> {
        let body = &result.proof.checkpoint.data;
        if self.pending_lost_member_result_location(body.room)?.is_some() {
            return Err(Error::PolicyRejected("room member result needs reconciliation"));
        }
        let address = LostMemberResultLocation { scope: result.scope, previous: body.old_member.leaf,
            member: body.old_member.floor.scope.incarnation, request: result.proof.candidate.intent.data.request,
            stage: result.subject };
        let raw = runtime2::packed(&address, PENDING_CAP)?;
        self.put(retained_key(body.room, ISSUER_PENDING)?, &raw, (PENDING_CAP - raw.len()) as u64, true)
    }

    pub(super) fn pending_lost_member_result_route(
        &mut self, scope: RecoveryScope, current: &Record,
    ) -> Result<Option<ActiveRoomRoute>> {
        let Some(address) = self.pending_lost_member_result_location(current.id())? else { return Ok(None); };
        if address.scope != scope { return Ok(None); }
        let saved = self.read_lost_member_result(current.id(), address.member)?.ok_or(Error::OwnerMismatch)?;
        let next = saved.proof.candidate.leaf.leaf();
        let old = &saved.proof.checkpoint.data;
        let child = saved.proof.issuer_stage.data.child;
        if current.phase != Phase::Active || current.conflict.is_some() || current.closure.is_some()
            || current.local.as_ref().is_none_or(|own| own.data.id != old.issuer.leaf
                || own.data.peer.device != old.issuer.device || own.data.peer != current.creator()
                || !current.roster.contains(own))
            || !current.roster.contains(next) || current.head.epoch < child.epoch
            || (current.head.epoch == child.epoch && current.head != child)
        {
            return Ok(None);
        }
        if saved.scope != scope || saved.subject != address.stage
            || saved.proof.installed.data.request != address.request || old.old_member.leaf != address.previous
        {
            return Err(Error::Integrity("room member result publication binding"));
        }
        Ok(Some(saved.direction.announcement(scope, &saved.proof)?))
    }

    pub(in crate::vault::indexed_dialog) fn check_ack_lost_member_result(
        &mut self, work: &AcknowledgeLostMemberActivation,
    ) -> Result<Option<(Id, CommittedLostMember)>> {
        let RecoveryScope::Room { room, leaf, .. } = work.scope else { return Err(Error::OwnerMismatch); };
        let settings = self.read_recovery_settings()?;
        if settings.generation != work.generation || !settings.allows(work.scope)
            || work.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room member readback permission changed"));
        }
        let current = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let anchor = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        let prior = anchor.policy.data.members.iter().find(|row| row.leaf == work.previous).ok_or(Error::OwnerMismatch)?;
        let mut result = self.read_lost_member_result(room, prior.floor.scope.incarnation)?.ok_or(Error::OwnerMismatch)?;
        if result.scope != work.scope || result.proof.checkpoint.data.issuer.leaf != leaf
            || work.receipt.data.request != result.proof.candidate.intent.data.request
            || work.receipt.data.stage != result.subject || current.phase != Phase::Active
            || current.conflict.is_some() || current.closure.is_some()
            || current.local.as_ref().is_none_or(|own| own.data.id != leaf || own.data.peer != current.creator()
                || !current.roster.contains(own))
            || !current.roster.contains(result.proof.candidate.leaf.leaf())
        {
            return Err(Error::Conflict);
        }
        result.proof.check_activation_receipt(&result.transition, &work.receipt).map_err(|_| Error::Conflict)?;
        if let Some(known) = &result.acknowledged {
            return if known == &work.receipt { Ok(None) } else { Err(Error::Conflict) };
        }
        let active = self.pending_lost_member_result_location(room)?.ok_or(Error::OwnerMismatch)?;
        if active.scope != work.scope || active.member != prior.floor.scope.incarnation
            || active.request != work.receipt.data.request || active.stage != work.receipt.data.stage
        {
            return Err(Error::Conflict);
        }
        result.acknowledged = Some(work.receipt.clone());
        Ok(Some((active.member, result)))
    }

    pub(in crate::vault::indexed_dialog) fn ack_lost_member_result(
        &mut self, work: &AcknowledgeLostMemberActivation,
    ) -> Result<()> {
        let Some((member, result)) = self.check_ack_lost_member_result(work)? else { return Ok(()); };
        let room = result.proof.checkpoint.data.room;
        // An ACK can be durable while the response is lost. Keep this single
        // exact direction through ordinary reopen, until another local stage
        // needs it or the roster retires its endpoint. The member has already
        // installed the proved seat when this acknowledgement is accepted.
        self.save_lost_member_result(room, member, &result)
    }
}
