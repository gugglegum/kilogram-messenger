//! Store one KeyPackage after authenticating the current issuer.
//! The durable operation is independent of TLS reconnects and reuses the
//! credential and request chosen in the displayed local member-start action.
use super::{lost_member_probe::LostMemberIssuerProof, *};
use crate::ordered_dialog::runtime2::{groups_mls::WorkingMls, recovery_readout::StreamTurn};
use kilogram_protocol::recovery_room_v1 as recovery;
use std::sync::atomic::Ordering;

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn store_lost_member_issuer_checkpoint(
        &mut self, confirmed: LostMemberIssuerProof, endpoint: Id, action: Id, turn: &StreamTurn,
    ) -> Result<recovery::LostMemberCandidate> {
        turn.check()?;
        let wall = now()?;
        let settings = self.repository.recovery_settings()?;
        ensure!(settings.generation == confirmed.settings && settings.allows(confirmed.scope)
            && self.account_network_requested && self.local_scope_authorized && !self.needs_reopen
            && !self.stop.load(Ordering::Acquire) && self.route.lan().is_none()
            && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
            && self.endpoint.as_ref().is_some_and(|(_, addr)| addr.id.as_bytes() == &endpoint)
            && wall >= self.clock_high_water.load(Ordering::Acquire)
            && wall >= self.repository.account_profile()?.wall_high_water && !hooks::load()?.authority_read_failure,
            "Разрешение вернуть участие изменилось");
        let (room, ready, descriptor) = self.repository.restored_room_member(confirmed.scope)?
            .context("Подготовленное участие недоступно")?;
        let old_policy = &ready.policy().data;
        let policy = recovery::Policy::verify(
            ready.policy(), ready.receipts(), &old_policy.members, old_policy.creator, old_policy.roster,
        )?;
        let (verified, _) = policy.check_lost_member_checkpoint(&confirmed.checkpoint, None)?;
        let checkpoint = &confirmed.checkpoint.data;
        ensure!(verified == confirmed.digest && checkpoint.room == room.room && checkpoint.genesis == room.genesis_digest
            && room.leaf == Some(checkpoint.old_member.leaf) && checkpoint.head.epoch >= room.head.epoch
            && (checkpoint.head.epoch > room.head.epoch || checkpoint.head == room.head),
            "Показанный состав комнаты изменился");
        if let Some(saved) = self.repository.lost_member_candidate(confirmed.scope)? {
            ensure!(saved.checkpoint == confirmed.checkpoint && saved.prior_creator.is_none()
                && saved.proposal.intent.data.request == confirmed.request,
                "Сначала сверяйте уже подготовленное место");
            return Ok(saved.proposal.clone());
        }
        let keys = self.repository.lost_member_keys(confirmed.scope)?
            .context("Удостоверение участия ещё не подготовлено")?;
        let grant = keys.grant()?;
        let material = keys.keys();
        let previous = checkpoint.old_member;
        ensure!(keys.request() == confirmed.request && grant.check_floor(previous.floor).is_ok()
            && grant.floor().revision > previous.floor.revision
            && material.authority_nonce()?.protected_bytes() == &descriptor.derivation_nonce,
            "Удостоверение запроса участия изменилось");
        let kind = if room.channel { Kind::Channel } else { Kind::Group };
        let invite = recovery::LostMemberIntent::invitation(confirmed.request, room.room, previous.leaf, checkpoint.head)?;
        let workspace = WorkingMls::empty(room.room);
        let signer = material.signing();
        let leaf = workspace.create_leaf_in(
            &signer, group::scoped::peer(&grant)?, recovery::successor_leaf_id(&grant)?, invite, kind.leaf(false),
        )?;
        let package = group::Limited::new(workspace.key_package(&leaf)?)?;
        let replacement = recovery::Membership { leaf: leaf.data.id, device: leaf.data.peer.device, floor: grant.floor() };
        let intent = recovery::LostMemberIntent {
            request: confirmed.request, checkpoint: confirmed.digest, previous, replacement,
            package: group::digest(b"kg/room-recovery/key-package/v1", &package),
        }.sign(&signer)?;
        let proposal = recovery::LostMemberCandidate { intent, leaf: recovery::SuccessorLeafProof::from_grant(leaf, &grant)?, package };
        policy.check_lost_member_candidate(&confirmed.checkpoint, None, &proposal)?;
        let pending = db::groups::LostMemberCandidateState::from_approved_offer(
            confirmed.checkpoint, None, proposal.clone(), material, workspace.storage_snapshot()?,
        )?;
        let change = db::AccountOperation::SaveLostMemberCandidate(Box::new(db::groups::SaveLostMemberCandidate {
            scope: confirmed.scope, settings_generation: confirmed.settings, wall, pending,
        }));
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок проверки комнаты")?, change, turn)?;
        Ok(proposal)
    }
}
