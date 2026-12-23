//! Commit one already confirmed member replacement and retain its result.
//! The transport exposes the installed certificate only after this returns.
use super::*;
use super::lost_member_result_authority::LostMemberResultTurn;
use crate::ordered_dialog::runtime2::recovery_readout::StreamTurn;
use kilogram_protocol::recovery_room_v1 as recovery;

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn commit_exact_lost_room_member(
        &mut self, exact: &LostMemberResultTurn, expected: recovery::SessionProof,
        remote: &Signed<recovery::SessionProof>, confirmation: Signed<recovery::LostMemberStage>, turn: &StreamTurn,
    ) -> Result<recovery::LostMemberReadback> {
        self.verify_lost_member_result_turn(exact, expected, remote, turn)?;
        ensure!(exact.side == recovery::Side::Holder);
        let room = exact.selected.room;
        if let Some(result) = self.repository.room_lost_member_commit(exact.scope, exact.previous, exact.selected.request)? {
            ensure!(result.proof.member_stage == confirmation && result.subject == exact.selected.selected);
            return Ok(recovery::LostMemberReadback::Committed(Box::new(result.transition)));
        }
        let wall = now()?;
        let Some(pending) = self.repository.room_lost_member_issuer_stage(room)? else {
            anyhow::bail!("Подготовленный запрос возвращения недоступен");
        };
        let stage = &pending.staged;
        let displayed = stage.display()?;
        ensure!(displayed == exact.selected.selected && stage.candidate.intent.data.request == exact.selected.request,
            "Подготовленное участие изменилось");
        if wall >= stage.issuer_stage.data.expires {
            return Ok(recovery::LostMemberReadback::AwaitingRenewal { request: exact.selected.request, stage: displayed });
        }
        let current = self.repository.group_record(room)?.context("Комната недоступна")?;
        let revision = current.revision;
        let kind = current.kind()?;
        let anchor = self.repository.room_recovery_current_policy(room)?.context("Политика комнаты изменилась")?;
        let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&current.roster, group::MAX_CONTROL)?);
        let policy = anchor.validate(&current, roster)?;
        let checked = stage.checked(&policy, None)?;
        let receipt = checked.installed_receipt(
            &stage.issuer_stage, &confirmation, &stage.after, &stage.commit, &stage.welcome, wall, &self.group_signer(room)?,
        )?;
        let proof = recovery::LostMemberTransition {
            policy: anchor.policy, receipts: anchor.receipts, prior_creator: None,
            member: recovery::LostMemberCommitProof { checkpoint: stage.checkpoint.clone(), candidate: stage.candidate.clone(),
                issuer_stage: stage.issuer_stage.clone(), member_stage: confirmation.clone(),
                installed: receipt.clone(), after: stage.after.clone() },
        };
        let change = self.lost_member_issuer_change(current, &pending, proof, wall)?;
        let result = change.apply.retain_transition.clone().context("Точное изменение комнаты недоступно")?;
        let channel = (kind == Kind::Channel).then_some(Box::new(change.channel));
        let work = db::AccountOperation::CommitLostMemberIssuer(Box::new(db::groups::CommitLostMemberIssuer {
            scope: exact.scope, settings_generation: exact.generation, expected_revision: revision, wall, displayed,
            confirmation, receipt, group: Box::new(change.apply), channel,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall, stage.issuer_stage.data.expires, work, turn)?;
        self.revoke_room_recovery_dispatches(room);
        Ok(recovery::LostMemberReadback::Committed(Box::new(result)))
    }

    pub(in crate::ordered_dialog::runtime2) fn activate_confirmed_lost_member(
        &mut self, exact: &LostMemberResultTurn, expected: recovery::SessionProof,
        remote: &Signed<recovery::SessionProof>, transition: Signed<group::Transition>, turn: &StreamTurn,
    ) -> Result<Signed<recovery::LostMemberActivated>> {
        self.verify_lost_member_result_turn(exact, expected, remote, turn)?;
        ensure!(exact.side == recovery::Side::Other);
        let scope = exact.scope;
        let generation = exact.generation;
        let db::RecoveryScope::Room { room, .. } = scope else { anyhow::bail!("Выбрана другая комната"); };
        if let Some(known) = self.repository.room_lost_member_active_result(scope)? {
            ensure!(known.decision == transition, "Другой результат комнаты уже сохранён");
            return Ok(known.receipt);
        }
        let saved = self.repository.room_lost_member_confirmation(scope)?.context("Подтверждение участия не сохранено")?;
        let candidate = self.repository.lost_member_candidate(scope)?.context("Подготовленное участие недоступно")?;
        let group::Change::RecoveredMember { proof } = &transition.data.change else {
            anyhow::bail!("Получено другое решение комнаты");
        };
        let body = &transition.data;
        ensure!(body.group == room && proof.prior_creator.is_none() && proof.member.checkpoint == candidate.checkpoint
            && proof.member.candidate == candidate.proposal && proof.member.issuer_stage == saved.stage.issuer_stage
            && proof.member.member_stage == saved.confirmed && body.commit == saved.stage.commit,
            "Получено другое решение комнаты");
        let policy = proof.checked_policy()?;
        let (_, issuer) = policy.check_lost_member_checkpoint(&candidate.checkpoint, None)?;
        let kind = if self.repository.restored_room_member(scope)?
            .context("Прежнее участие недоступно")?.0.channel { Kind::Channel } else { Kind::Group };
        policy.check_scoped_opening(&saved.origin, kind, candidate.checkpoint.data.genesis)?;
        ensure!(saved.origin.room() == room
            && db::groups::RoomOrigin::from(saved.origin.clone()).first_known_creator() == issuer);
        transition.verify(issuer.device, kind.transition(), group::MAX_CONTROL)?;
        proof.verify(candidate.checkpoint.data.genesis, kind, issuer, body)?;
        let mut record = Record::from_recovery_opening(saved.origin.clone(), body.head)?;
        record.phase = Phase::Active;
        record.roster = body.roster.clone();
        record.local = Some(candidate.proposal.leaf.leaf().clone());
        let pinned = db::groups::RecoveryPolicyProof { policy: proof.policy.clone(), receipts: proof.receipts.clone() };
        let returned = super::super::scoped_rooms::ReturnedMember::from_durable(pinned, None, proof.member.clone(), &record)?;
        let keys = candidate.scoped_keys();
        let receipt = proof.member.sign_activation_receipt(&transition, &keys.signing())?;
        let identity = super::super::scoped_rooms::RoomIdentity::returned_member(&record, returned,
            super::super::scoped_rooms::LocalKeys::new(&keys.signing(), &keys.authority_nonce()?), &proof.policy.data.opening)?;
        let channel = if kind == Kind::Channel {
            let membership = group::digest(b"channels/1/decision", &group::encode(
                &group::Decision::Commit(transition.clone()), group::MAX_CONTROL)?);
            let state = db::groups::ChannelState { membership, cursors: Default::default(), intents: Default::default(), skipped: 0 };
            Some(Box::new(db::groups::ChannelApply { state: Some(state),
                epochs: group::Limited::new(vec![db::groups::ChannelEpoch::new(body.head)])?, ..Default::default() }))
        } else { None };
        let mut change = Change::new(record);
        change.apply.secrets = SecretChange::Replace(super::super::scoped_rooms::combine(&identity, &saved.provider())?.to_vec());
        let wall = now()?;
        let operation = db::AccountOperation::ActivateLostRoomMember(Box::new(db::groups::ActivateLostMember {
            scope, settings_generation: generation, wall, decision: transition, receipt: receipt.clone(),
            group: Box::new(change.apply), channel,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?, operation, turn)?;
        self.revoke_room_recovery_dispatches(room);
        Ok(receipt)
    }

    pub(in crate::ordered_dialog::runtime2) fn acknowledge_member_activation(
        &mut self, exact: &LostMemberResultTurn, expected: recovery::SessionProof,
        remote: &Signed<recovery::SessionProof>, receipt: Signed<recovery::LostMemberActivated>, turn: &StreamTurn,
    ) -> Result<()> {
        self.verify_lost_member_result_turn(exact, expected, remote, turn)?;
        ensure!(exact.side == recovery::Side::Holder && receipt.data.stage == exact.selected.selected);
        let wall = now()?;
        let operation = db::AccountOperation::AcknowledgeLostMemberActivation(Box::new(db::groups::AcknowledgeLostMemberActivation {
            scope: exact.scope, generation: exact.generation, wall, previous: exact.previous, receipt,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок ответа комнаты")?, operation, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn accept_member_activation_notice(
        &mut self, exact: &LostMemberResultTurn, expected: recovery::SessionProof,
        remote: &Signed<recovery::SessionProof>, receipt: Signed<recovery::LostMemberActivated>, turn: &StreamTurn,
    ) -> Result<()> {
        self.verify_lost_member_result_turn(exact, expected, remote, turn)?;
        ensure!(exact.side == recovery::Side::Other);
        let wall = now()?;
        let operation = db::AccountOperation::ConfirmLostMemberActivationReceipt(Box::new(db::groups::ConfirmLostMemberActivationReceipt {
            scope: exact.scope, generation: exact.generation, wall, receipt,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок ответа комнаты")?, operation, turn)
    }
}
