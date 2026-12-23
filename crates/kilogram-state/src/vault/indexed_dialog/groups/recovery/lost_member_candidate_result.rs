//! The new member keeps the exact activation receipt until the issuer
//! acknowledges it. Reconciliation never repeats the installation.
use super::*;
use super::{lost_member_activate::ActiveLostMember, lost_member_direction::lost_member_readback_target};

#[derive(Clone, Serialize)]
pub struct ConfirmLostMemberActivationReceipt {
    pub scope: RecoveryScope,
    pub generation: u64,
    pub wall: u64,
    pub receipt: group::Signed<recovery::LostMemberActivated>,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn active_lost_member_result_route(
        &mut self, scope: RecoveryScope, current: &Record,
    ) -> Result<Option<ActiveRoomRoute>> {
        let Some(result) = self.read_active_lost_member(scope)? else { return Ok(None); };
        if result.acknowledged || current.phase != Phase::Active || current.conflict.is_some() || current.closure.is_some()
            || current.local.as_ref().is_none_or(|own| own.data.id != result.receipt.data.successor || !current.roster.contains(own))
        {
            return Ok(None);
        }
        let group::Change::RecoveredMember { proof } = &result.decision.data.change else { return Err(Error::Conflict); };
        let checkpoint = &proof.member.checkpoint.data;
        if !current.roster.iter().any(|leaf| leaf.data.id == checkpoint.issuer.leaf
            && leaf.data.peer == current.creator() && leaf.data.peer.device == checkpoint.issuer.device)
        {
            return Ok(None);
        }
        if result.readback.commitment().ok() != Some(proof.member.issuer_stage.data.readback) {
            return Err(Error::Integrity("room activation result lookup key"));
        }
        Ok(Some(ActiveRoomRoute {
            scope,
            binding: kilogram_protocol::recovery_route_v1::Binding {
                slot: proof.member.issuer_stage.data.intent,
                generation: checkpoint.revision.checked_add(1).ok_or(Error::Bound("room route generation"))?,
                destination: 0,
            },
            purpose: kilogram_protocol::recovery_route_v1::Use::ReadReturnedMember,
            key: result.readback.clone(), publisher: None, peer: checkpoint.issuer.leaf,
        }))
    }

    pub(in crate::vault::indexed_dialog) fn check_member_activation_notice(
        &mut self, work: &ConfirmLostMemberActivationReceipt,
    ) -> Result<Option<ActiveLostMember>> {
        let settings = self.read_recovery_settings()?;
        if settings.generation != work.generation || !settings.allows(work.scope)
            || work.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room member readback permission changed"));
        }
        let RecoveryScope::Room { room, .. } = work.scope else { return Err(Error::OwnerMismatch); };
        let mut result = self.read_active_lost_member(work.scope)?.ok_or(Error::OwnerMismatch)?;
        let current = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        if result.receipt != work.receipt || current.phase != Phase::Active
            || current.local.as_ref().is_none_or(|own| own.data.id != result.receipt.data.successor || !current.roster.contains(own))
        {
            return Err(Error::Conflict);
        }
        if result.acknowledged { return Ok(None); }
        result.acknowledged = true;
        Ok(Some(result))
    }

    pub(in crate::vault::indexed_dialog) fn apply_member_activation_notice(
        &mut self, work: &ConfirmLostMemberActivationReceipt,
    ) -> Result<()> {
        let Some(result) = self.check_member_activation_notice(work)? else { return Ok(()); };
        self.save_active_lost_member(&result)
    }

    pub(super) fn lost_member_candidate_readback_route(
        &mut self, scope: RecoveryScope,
    ) -> Result<Option<ActiveRoomRoute>> {
        let Some(known) = self.read_lost_member_confirmation(scope)? else { return Ok(None); };
        Ok(Some(lost_member_readback_target(scope, &known.stage)?))
    }
}
