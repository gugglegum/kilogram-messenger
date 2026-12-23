//! Exact current authority for a fresh returned-member commit or readback.
use super::*;
use crate::ordered_dialog::runtime2::recovery_readout::StreamTurn;
use kilogram_protocol::recovery_room_v1 as recovery;

#[derive(Clone, Eq, PartialEq)]
pub(in crate::ordered_dialog::runtime2) struct LostMemberResultTurn {
    hello: recovery::LostMemberReadbackHello,
    pub scope: db::RecoveryScope,
    pub generation: u64,
    pub side: recovery::Side,
    pub selected: recovery::SessionBinding,
    pub previous: Id,
    members: [recovery::Membership; 2],
    endpoints: [Id; 2],
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn outgoing_lost_member_result(
        &self, scope: db::RecoveryScope, generation: u64, endpoint: Id, turn: &StreamTurn,
    ) -> Result<recovery::LostMemberReadbackHello> {
        self.check_lost_member_probe_session(scope, generation, endpoint, turn)?;
        let challenge = super::super::recovery_readout::challenge()?;
        if let Some(active) = self.repository.room_lost_member_active_result(scope)? {
            ensure!(!active.acknowledged, "Ответ о принятом участии уже сохранён");
            let group::Change::RecoveredMember { proof } = &active.decision.data.change else {
                anyhow::bail!("Сохранённое решение относится к другому изменению");
            };
            return Ok(recovery::LostMemberReadbackHello::from_committed(&proof.member, challenge)?);
        }
        let current = self.repository.room_lost_member_confirmation(scope)?
            .context("Подтверждённое участие недоступно")?;
        Ok(recovery::LostMemberReadbackHello::from_stage(&current.stage, challenge)?)
    }

    pub(in crate::ordered_dialog::runtime2) fn admit_lost_member_result_turn(
        &self, hello: recovery::LostMemberReadbackHello, side: recovery::Side, expected: Option<db::RecoveryScope>,
        endpoint: Id, remote: Id, turn: &StreamTurn,
    ) -> Result<LostMemberResultTurn> {
        let generation = self.repository.recovery_settings()?.generation;
        let (scope, policy, checkpoint, candidate, staged) = match side {
            recovery::Side::Other => {
                let scope = expected.context("Выбранное участие недоступно")?;
                self.check_lost_member_probe_session(scope, generation, endpoint, turn)?;
                if let Some(active) = self.repository.room_lost_member_active_result(scope)? {
                    let row = self.repository.group_record(hello.room)?.context("Комната недоступна")?;
                    let group::Change::RecoveredMember { proof } = &active.decision.data.change else {
                        anyhow::bail!("Сохранённое решение относится к другому изменению");
                    };
                    let issuer = proof.member.checkpoint.data.issuer;
                    ensure!(row.phase == Phase::Active && row.conflict.is_none() && row.closure.is_none()
                        && row.local.as_ref() == Some(proof.member.candidate.leaf.leaf())
                        && row.roster.contains(proof.member.candidate.leaf.leaf())
                        && row.roster.iter().any(|leaf| leaf.data.id == issuer.leaf
                            && leaf.data.peer == row.creator() && leaf.data.peer.device == issuer.device),
                        "Возвращённое участие больше не действует");
                    let policy = proof.checked_policy()?;
                    proof.member.check(&policy, None)?;
                    (scope, policy, proof.member.checkpoint.clone(), proof.member.candidate.clone(), proof.member.issuer_stage.clone())
                } else {
                    let (_, saved, _) = self.repository.restored_room_member(scope)?.context("Прежнее участие недоступно")?;
                    let current = self.repository.room_lost_member_confirmation(scope)?.context("Подтверждение участия недоступно")?;
                    let pin = saved.policy();
                    let old = &pin.data;
                    let policy = recovery::Policy::verify(pin, saved.receipts(), &old.members, old.creator, old.roster)?;
                    let stage = &current.stage;
                    stage.checked(&policy, None)?;
                    (scope, policy, stage.checkpoint.clone(), stage.candidate.clone(), stage.issuer_stage.clone())
                }
            }
            recovery::Side::Holder => {
                let row = self.repository.group_record(hello.room)?.context("Комната недоступна")?;
                let pinned = self.repository.room_recovery_pinned_policy(hello.room)?.context("Прежняя политика комнаты недоступна")?;
                let body = &pinned.policy.data;
                let scope = db::RecoveryScope::Room { room: hello.room, leaf: body.creator, revision: body.revision };
                ensure!(expected.is_none_or(|value| value == scope));
                self.check_lost_member_probe_session(scope, generation, endpoint, turn)?;
                let policy = recovery::Policy::verify(&pinned.policy, &pinned.receipts, &body.members, body.creator, body.roster)?;
                let issuer = policy.exact_member(body.creator)?;
                ensure!(row.phase == Phase::Active && row.pending.is_none() && row.closure.is_none() && row.conflict.is_none()
                    && row.local.as_ref().is_some_and(|leaf| leaf.data.id == issuer.leaf
                        && leaf.data.peer == row.creator() && leaf.data.peer.device == issuer.device
                        && leaf.data.peer.certificate == issuer.floor.digest
                        && &leaf.data.peer.account == issuer.floor.authority.as_bytes()
                        && row.roster.contains(leaf)),
                    "Текущее участие издателя изменилось");
                if let Some(result) = self.repository.room_lost_member_commit(scope, hello.previous, hello.request)? {
                    let proof = result.proof;
                    let next = proof.candidate.leaf.leaf();
                    ensure!(result.subject == hello.staged && row.roster.contains(next)
                        && row.head.epoch >= proof.issuer_stage.data.child.epoch
                        && (row.head.epoch > proof.issuer_stage.data.child.epoch || row.head == proof.issuer_stage.data.child),
                        "Возвращённое участие больше не действует");
                    proof.check(&policy, None)?;
                    (scope, policy, proof.checkpoint, proof.candidate, proof.issuer_stage)
                } else {
                    let saved = self.repository.room_lost_member_issuer_stage(hello.room)?.context("Прежний этап комнаты недоступен")?;
                    let stage = &saved.staged;
                    ensure!(stage.checkpoint.data.head == row.head && stage.checkpoint.data.roster == row.roster);
                    stage.checked(&policy, None)?;
                    (scope, policy, stage.checkpoint.clone(), stage.candidate.clone(), stage.issuer_stage.clone())
                }
            }
        };
        let selected = hello.bind(&policy, &checkpoint, &candidate, &staged, None)?;
        ensure!(hello.previous == candidate.intent.data.previous.leaf);
        let mut endpoints = [remote; 2];
        endpoints[side.index()] = endpoint;
        Ok(LostMemberResultTurn { hello, scope, generation, side, selected, previous: hello.previous,
            members: [checkpoint.data.issuer, candidate.intent.data.replacement], endpoints })
    }

    pub(in crate::ordered_dialog::runtime2) fn current_lost_member_result_turn(
        &self, exact: &LostMemberResultTurn, turn: &StreamTurn,
    ) -> Result<()> {
        let index = exact.side.index();
        let current = self.admit_lost_member_result_turn(exact.hello, exact.side, Some(exact.scope),
            exact.endpoints[index], exact.endpoints[1 - index], turn)?;
        ensure!(current == *exact, "Граница сверки участия изменилась");
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_lost_member_result_turn(
        &self, exact: &LostMemberResultTurn, own: recovery::SessionProof, turn: &StreamTurn,
    ) -> Result<Signed<recovery::SessionProof>> {
        self.current_lost_member_result_turn(exact, turn)?;
        ensure!(own.side == exact.side && own.selected == exact.selected && own.endpoints == exact.endpoints);
        let signer = match exact.side {
            recovery::Side::Holder => self.group_signer(exact.selected.room)?,
            recovery::Side::Other => match self.repository.room_lost_member_active_result(exact.scope)? {
                Some(_) => self.group_signer(exact.selected.room)?,
                None => self.repository.lost_member_candidate(exact.scope)?
                    .context("Удостоверение участия недоступно")?.scoped_keys().signing(),
            },
        };
        Ok(own.sign(&signer, exact.members[own.side.index()])?)
    }

    pub(super) fn verify_lost_member_result_turn(
        &self, exact: &LostMemberResultTurn, other: recovery::SessionProof,
        proof: &Signed<recovery::SessionProof>, turn: &StreamTurn,
    ) -> Result<()> {
        self.current_lost_member_result_turn(exact, turn)?;
        ensure!(other.side != exact.side && other.selected == exact.selected && other.endpoints == exact.endpoints);
        Ok(other.verify(proof, exact.members[other.side.index()])?)
    }

    pub(in crate::ordered_dialog::runtime2) fn proof_for_lost_member_result(
        &self, exact: &LostMemberResultTurn, issuer: recovery::SessionProof,
        proof: &Signed<recovery::SessionProof>, turn: &StreamTurn,
    ) -> Result<Signed<recovery::LostMemberStage>> {
        ensure!(exact.side == recovery::Side::Other);
        self.verify_lost_member_result_turn(exact, issuer, proof, turn)?;
        if let Some(active) = self.repository.room_lost_member_active_result(exact.scope)? {
            let group::Change::RecoveredMember { proof } = &active.decision.data.change else {
                anyhow::bail!("Сохранённое решение относится к другому изменению");
            };
            ensure!(active.receipt.data.stage == exact.selected.selected);
            return Ok(proof.member.member_stage.clone());
        }
        let known = self.repository.room_lost_member_confirmation(exact.scope)?.context("Подтверждение участия недоступно")?;
        ensure!(known.stage.display()? == exact.selected.selected);
        Ok(known.confirmed.clone())
    }
}
