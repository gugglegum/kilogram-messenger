//! Verify and stage the same-room Welcome away from the act of joining it.
use super::*;
use crate::ordered_dialog::runtime2::{groups_mls::WorkingMls, recovery_readout::StreamTurn};
use kilogram_protocol::recovery_room_v1 as recovery;
use kilogram_protocol::scoped_room_recovery_origin_v1::ScopedRoomRecoveryOrigin;

impl Owner2 {
    fn lost_member_welcome_basis(
        &self, scope: db::RecoveryScope, generation: u64, endpoint: Id, turn: &StreamTurn,
    ) -> Result<(kilogram_state::RecoveryRoom, recovery::VerifiedPolicy, db::groups::LostMemberCandidateState)> {
        self.check_lost_member_probe_session(scope, generation, endpoint, turn)?;
        let (room, ready, _) = self.repository.restored_room_member(scope)?.context("Прежнее участие недоступно")?;
        let pinned = ready.policy();
        let old = &pinned.data;
        let verified = recovery::Policy::verify(pinned, ready.receipts(), &old.members, old.creator, old.roster)?;
        let candidate = self.repository.lost_member_candidate(scope)?.context("Подготовленный запрос участия недоступен")?;
        Ok((room, verified, candidate))
    }

    pub(in crate::ordered_dialog::runtime2) fn check_lost_member_welcome_header(
        &self, scope: db::RecoveryScope, generation: u64, endpoint: Id,
        origin: &ScopedRoomRecoveryOrigin,
        header: &recovery::LostMemberWelcomeHeader, turn: &StreamTurn,
    ) -> Result<()> {
        let (room, policy, selected) = self.lost_member_welcome_basis(scope, generation, endpoint, turn)?;
        let kind = if room.channel { Kind::Channel } else { Kind::Group };
        policy.check_scoped_opening(origin, kind, room.genesis_digest)?;
        ensure!(origin.room() == room.room && header.checkpoint == selected.checkpoint
            && (header.issuer_stage.data.confirmed_at..header.issuer_stage.data.expires).contains(&now()?),
            "Подготовленное участие изменилось");
        header.verify_selection(&policy, selected.prior_creator.as_ref(), &selected.proposal)?;
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn store_lost_member_welcome_parts(
        &mut self, scope: db::RecoveryScope, generation: u64, endpoint: Id, origin: ScopedRoomRecoveryOrigin,
        header: recovery::LostMemberWelcomeHeader,
        commit: recovery::LostMemberWelcomePart, welcome: recovery::LostMemberWelcomePart, turn: &StreamTurn,
    ) -> Result<()> {
        self.check_lost_member_welcome_header(scope, generation, endpoint, &origin, &header, turn)?;
        let (room, policy, selected) = self.lost_member_welcome_basis(scope, generation, endpoint, turn)?;
        let staged = header.bind_parts(&policy, selected.prior_creator.as_ref(), selected.proposal.clone(), commit, welcome)?;
        let value = db::groups::ObservedLostMemberWelcome { origin, stage: staged };
        if self.repository.room_lost_member_observed_welcome(scope)?.as_ref() == Some(&value) {
            return Ok(());
        }
        let (_, issuer) = policy.check_lost_member_checkpoint(&selected.checkpoint, selected.prior_creator.as_ref())?;
        let workspace = WorkingMls::restore(room.room, &selected.provider())?;
        workspace.welcome(&value.stage.welcome, issuer, selected.proposal.leaf.leaf(),
            value.stage.issuer_stage.data.child, &value.stage.after)?;
        let wall = now()?;
        let work = db::AccountOperation::SaveObservedLostMemberWelcome(Box::new(db::groups::SaveObservedLostMemberWelcome {
            scope, settings_generation: generation, wall, value,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки приглашения")?, work, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_observed_lost_member_welcome(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id, turn: &StreamTurn,
    ) -> Result<()> {
        let endpoint = self.endpoint.as_ref().map(|(_, current)| *current.id.as_bytes())
            .context("Адрес устройства для восстановления недоступен")?;
        let (room, policy, selected) = self.lost_member_welcome_basis(scope, generation, endpoint, turn)?;
        let observed = self.repository.room_lost_member_observed_welcome(scope)?
            .context("Показанный состав комнаты недоступен")?;
        ensure!(observed.display()? == displayed, "Показанное участие изменилось");
        self.check_lost_member_welcome_header(scope, generation, endpoint, &observed.origin,
            &observed.stage.transfer_header(), turn)?;
        let (_, issuer) = policy.check_lost_member_checkpoint(&selected.checkpoint, selected.prior_creator.as_ref())?;
        let workspace = WorkingMls::restore(room.room, &selected.provider())?;
        workspace.welcome(&observed.stage.welcome, issuer, selected.proposal.leaf.leaf(),
            observed.stage.issuer_stage.data.child, &observed.stage.after)?;
        let wall = now()?;
        let checked = observed.stage.checked(&policy, selected.prior_creator.as_ref())?;
        let signed = checked.confirm_member_stage(&observed.stage.issuer_stage, &observed.stage.after,
            &observed.stage.commit, &observed.stage.welcome, wall, &selected.scoped_keys().signing())?;
        let deadline = observed.stage.issuer_stage.data.expires;
        let value = db::groups::ConfirmedLostMemberWelcome::from_verified_welcome(observed, signed, workspace.snapshot()?)?;
        let work = db::AccountOperation::ConfirmLostMemberWelcome(Box::new(db::groups::ConfirmLostMemberWelcome {
            scope, settings_generation: generation, wall, displayed, value,
        }));
        self.commit_room_recovery_work(action, wall, deadline, work, turn)
    }
}
