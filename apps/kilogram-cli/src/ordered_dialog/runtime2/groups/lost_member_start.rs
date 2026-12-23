//! Select one protected candidate credential for the chosen prior room seat.
use super::*;
use crate::ordered_dialog::runtime2::{owner_scoped::LocalScopedDevice, recovery_readout::StreamTurn};
use kilogram_protocol::recovery_room_v1 as recovery;
use std::sync::atomic::Ordering;

fn display_member_start(
    scope: db::RecoveryScope, generation: u64,
    room: &kilogram_state::RecoveryRoom, policy: &recovery::VerifiedPolicy,
) -> Result<Id> {
    let leaf = room.leaf.context("Прежнее место участника недоступно")?;
    let old = policy.exact_member(leaf)?;
    Ok(group::digest(b"kg/room-recovery/start-ordinary-member/v1", &group::encode(
        &(scope, generation, room.genesis_digest, policy.digest(), old), group::MAX_CONTROL)?))
}

impl Owner2 {
    pub(super) fn lost_member_start_choice(
        &self, scope: db::RecoveryScope, generation: u64, wall: u64,
    ) -> Result<Option<crate::peer_app::RoomReplacementChoice>> {
        let current = self.repository.recovery_settings()?;
        if current.generation != generation || !current.allows(scope)
            || !self.local_scope_authorized || !self.account_network_requested
            || self.needs_reopen || self.stop.load(Ordering::Acquire) || self.endpoint.is_none()
            || self.route.lan().is_some()
            || self.route.effective()? == kilogram_transport_iroh::RoutePolicy::RelayOnly
            || wall < self.clock_high_water.load(Ordering::Acquire)
            || wall < self.repository.recovery_wall_floor()? || hooks::load()?.authority_read_failure
        {
            return Ok(None);
        }
        let Some((room, prepared, _)) = self.repository.restored_room_member(scope)? else { return Ok(None); };
        if self.repository.lost_member_keys(scope)?.is_some() { return Ok(None); }
        let signed = prepared.policy();
        let policy = &signed.data;
        let verified = recovery::Policy::verify(signed, prepared.receipts(), &policy.members, policy.creator, policy.roster)?;
        let displayed = display_member_start(scope, generation, &room, &verified)?;
        Ok(Some(crate::peer_app::RoomReplacementChoice::ReserveMember { displayed: hex(&displayed) }))
    }

    fn current_lost_member_preparation(
        &self, scope: db::RecoveryScope, generation: u64, wall: u64,
    ) -> Result<(kilogram_state::RecoveryRoom, kilogram_state::PreparedRoom, kilogram_state::ScopedRecoveryDescriptor)> {
        let current = self.repository.recovery_settings()?;
        ensure!(current.generation == generation && current.allows(scope)
            && self.account_network_requested && self.local_scope_authorized && !self.needs_reopen
            && !self.stop.load(Ordering::Acquire) && self.endpoint.is_some()
            && self.route.lan().is_none()
            && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
            && wall >= self.clock_high_water.load(Ordering::Acquire)
            && wall >= self.repository.recovery_wall_floor()? && !hooks::load()?.authority_read_failure,
            "Разрешение вернуть участие изменилось");
        self.repository.restored_room_member(scope)?.context("Прежнее участие недоступно")
    }

    pub(in crate::ordered_dialog::runtime2) fn reserve_lost_member_keys(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id, turn: &StreamTurn,
    ) -> Result<()> {
        turn.check()?;
        let wall = now()?;
        let (room, prepared, descriptor) = self.current_lost_member_preparation(scope, generation, wall)?;
        let signed = prepared.policy();
        let policy = &signed.data;
        let verified = recovery::Policy::verify(signed, prepared.receipts(), &policy.members, policy.creator, policy.roster)?;
        let previous_leaf = room.leaf.context("Прежнее место участника недоступно")?;
        let old = verified.exact_member(previous_leaf)?;
        let token = display_member_start(scope, generation, &room, &verified)?;
        ensure!(token == displayed, "Выбранное участие изменилось");
        if self.repository.lost_member_keys(scope)?.is_some() { return Ok(()); }
        let profile = self.repository.account_profile()?;
        let enrolled = kilogram_identity::DeviceCertificate::decode_and_verify(&profile.enrollment.certificate)?;
        let root_dir = self.recovery_root_dir.as_ref().context("Защищённое хранилище восстановления недоступно")?;
        let root = kilogram_identity::AccountRootState::load(root_dir)?;
        ensure!(root.account_id().as_bytes() == &profile.account && enrolled.device_id() == self.device().device_id(),
            "Профиль восстановления изменился");
        let credential = LocalScopedDevice::recover_from_descriptor(&root, &enrolled, &descriptor, old.floor, old.floor)?;
        let pending = db::groups::LostMemberKeys::from_grant(room.room, previous_leaf, shared_admin::random()?,
            credential.grant(), credential.keys())?;
        let save = db::AccountOperation::SaveLostMemberKeys(Box::new(db::groups::SaveLostMemberKeys {
            scope, settings_generation: generation, wall, pending,
        }));
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок подготовки участия")?, save, turn)
    }
}
