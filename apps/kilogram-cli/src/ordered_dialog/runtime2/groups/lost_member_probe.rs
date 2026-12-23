//! Admission for one fresh return probe. Presence never authorizes Welcome.
use super::*;
use crate::ordered_dialog::runtime2::recovery_readout::StreamTurn;
use kilogram_protocol::recovery_room_v1 as recovery;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

pub(in crate::ordered_dialog::runtime2) struct IssuedLostMemberCheckpoint {
    pub checkpoint: Signed<recovery::LostMemberCheckpoint>,
    permit: Arc<AtomicBool>,
}

impl IssuedLostMemberCheckpoint {
    pub fn check(&self) -> Result<()> {
        ensure!(self.permit.load(Ordering::Acquire), "Разрешение вернуть участие изменилось");
        Ok(())
    }
}

pub(in crate::ordered_dialog::runtime2) struct LostMemberIssuerProof {
    pub checkpoint: Signed<recovery::LostMemberCheckpoint>,
    pub digest: Id,
    pub request: group::RequestId,
    pub scope: db::RecoveryScope,
    pub settings: u64,
}

impl Owner2 {
    pub(super) fn check_lost_member_probe_session(
        &self, scope: db::RecoveryScope, generation: u64,
        endpoint: Id, turn: &StreamTurn,
    ) -> Result<()> {
        turn.check()?;
        let wall = now()?;
        let settings = self.repository.recovery_settings()?;
        ensure!(settings.generation == generation && settings.allows(scope)
            && self.account_network_requested && self.local_scope_authorized && !self.needs_reopen
            && !self.stop.load(Ordering::Acquire) && self.route.lan().is_none()
            && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
            && self.endpoint.as_ref().is_some_and(|(_, addr)| addr.id.as_bytes() == &endpoint)
            && wall >= self.clock_high_water.load(Ordering::Acquire)
            && wall >= self.repository.recovery_wall_floor()? && !hooks::load()?.authority_read_failure,
            "Разрешение вернуть участие изменилось");
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn outgoing_lost_member_probe(
        &self, scope: db::RecoveryScope, generation: u64, endpoint: Id,
        peer: recovery::LostMemberProbePeer, turn: &StreamTurn,
    ) -> Result<recovery::LostMemberProbe> {
        self.check_lost_member_probe_session(scope, generation, endpoint, turn)?;
        let (room, prepared, _) = self.repository.restored_room_member(scope)?
            .context("Прежнее участие недоступно")?;
        let body = &prepared.policy().data;
        let previous = room.leaf.context("Прежнее место участника недоступно")?;
        let policy = recovery::Policy::verify(prepared.policy(), prepared.receipts(), &body.members, body.creator, body.roster)?;
        let keys = self.repository.lost_member_keys(scope)?.context("Удостоверение участия ещё не подготовлено")?;
        ensure!(previous != body.creator
            && (peer != recovery::LostMemberProbePeer::Holder || previous != body.holder),
            "Выбранный собеседник для восстановления изменился");
        Ok(recovery::LostMemberProbe { room: room.room, policy: policy.digest(), previous,
            request: keys.request(), peer, challenge: super::super::recovery_readout::challenge()? })
    }

    pub(super) fn current_lost_member_responder(
        &self, hello: &recovery::LostMemberProbe, endpoint: Id, turn: &StreamTurn,
    ) -> Result<(Record, recovery::VerifiedPolicy, db::RecoveryScope, Id)> {
        let state = self.repository.room_recovery_current_policy(hello.room)?
            .context("Политика комнаты изменилась")?;
        let body = &state.policy.data;
        let responder = match hello.peer {
            recovery::LostMemberProbePeer::Holder => body.holder,
            recovery::LostMemberProbePeer::Issuer => body.creator,
        };
        let generation = self.repository.recovery_settings()?.generation;
        let scope = db::RecoveryScope::Room { room: hello.room, leaf: responder, revision: body.revision };
        self.check_lost_member_probe_session(scope, generation, endpoint, turn)?;
        let row = self.repository.group_record(hello.room)?.context("Комната недоступна")?;
        let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&row.roster, group::MAX_CONTROL)?);
        let verified = state.validate(&row, roster)?;
        let own = verified.exact_member(responder)?;
        let previous = verified.exact_member(hello.previous)?;
        ensure!(hello.policy == verified.digest() && previous.leaf != body.creator && previous.leaf != responder
            && row.phase == Phase::Active && row.pending.is_none() && row.closure.is_none() && row.conflict.is_none()
            && row.local.as_ref().is_some_and(|leaf| leaf.data.id == own.leaf && leaf.data.peer.device == own.device
                && leaf.data.peer.certificate == own.floor.digest && &leaf.data.peer.account == own.floor.authority.as_bytes()
                && row.roster.contains(leaf))
            && row.roster.iter().any(|leaf| leaf.data.id == previous.leaf && leaf.data.peer.device == previous.device
                && leaf.data.peer.certificate == previous.floor.digest && &leaf.data.peer.account == previous.floor.authority.as_bytes()),
            "Прежнее участие или полномочия хранителя изменились");
        Ok((row, verified, scope, body.genesis))
    }

    pub(super) fn check_lost_member_probe_binding(
        hello: &recovery::LostMemberProbe, claim: &recovery::LostMemberAdmission, endpoints: [Id; 2],
    ) -> Result<()> {
        ensure!(claim.room == hello.room && claim.policy == hello.policy
            && claim.previous == hello.previous && claim.request == hello.request
            && claim.challenges[0] == hello.challenge && claim.endpoints == endpoints,
            "Связь запроса о возвращении изменилась");
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_lost_member_probe(
        &self, hello: &recovery::LostMemberProbe, connection: [Id; 2],
        subject: recovery::LostMemberAdmission, turn: &StreamTurn,
    ) -> Result<Signed<recovery::LostMemberAdmission>> {
        Self::check_lost_member_probe_binding(hello, &subject, connection)?;
        let (_, policy, _, _) = self.current_lost_member_responder(hello, connection[1], turn)?;
        let signer = self.group_signer(hello.room)?;
        Ok(match hello.peer {
            recovery::LostMemberProbePeer::Holder => policy.sign_lost_member_holder_admission(subject, &signer)?,
            recovery::LostMemberProbePeer::Issuer => policy.sign_lost_member_issuer(subject, None, &signer)?,
        })
    }

    pub(in crate::ordered_dialog::runtime2) fn verify_lost_member_probe_reply(
        &self, scope: db::RecoveryScope, generation: u64,
        hello: &recovery::LostMemberProbe, connection: [Id; 2], subject: recovery::LostMemberAdmission,
        proof: &Signed<recovery::LostMemberAdmission>, turn: &StreamTurn,
    ) -> Result<Signed<recovery::LostMemberClaim>> {
        Self::check_lost_member_probe_binding(hello, &subject, connection)?;
        self.check_lost_member_probe_session(scope, generation, connection[0], turn)?;
        let (room, prepared, _) = self.repository.restored_room_member(scope)?
            .context("Прежнее участие недоступно")?;
        let body = &prepared.policy().data;
        let policy = recovery::Policy::verify(prepared.policy(), prepared.receipts(), &body.members, body.creator, body.roster)?;
        let keys = self.repository.lost_member_keys(scope)?.context("Удостоверение участия изменилось")?;
        ensure!(room.room == hello.room && room.leaf == Some(hello.previous) && keys.request() == hello.request
            && policy.digest() == hello.policy);
        match hello.peer {
            recovery::LostMemberProbePeer::Holder => policy.verify_lost_member_holder_admission(&subject, proof)?,
            recovery::LostMemberProbePeer::Issuer => policy.verify_lost_member_issuer(&subject, proof, None)?,
        }
        let grant = group::Limited::new(keys.grant()?.encode()?)?;
        Ok(policy.sign_lost_member_claim(recovery::LostMemberClaim { subject, grant }, &keys.keys().signing())?)
    }

    pub(in crate::ordered_dialog::runtime2) fn issue_lost_member_checkpoint(
        &mut self, hello: &recovery::LostMemberProbe, connection: [Id; 2],
        subject: &recovery::LostMemberAdmission, claimant: &Signed<recovery::LostMemberClaim>, turn: &StreamTurn,
    ) -> Result<IssuedLostMemberCheckpoint> {
        ensure!(hello.peer == recovery::LostMemberProbePeer::Issuer);
        Self::check_lost_member_probe_binding(hello, subject, connection)?;
        let (row, policy, scope, genesis) = self.current_lost_member_responder(hello, connection[1], turn)?;
        policy.verify_lost_member_claim(subject, claimant)?;
        let db::RecoveryScope::Room { leaf, revision, .. } = scope else { anyhow::bail!("Выбрана другая комната"); };
        let checkpoint = recovery::LostMemberCheckpoint { room: hello.room, genesis,
            policy: policy.digest(), revision, head: row.head, roster: row.roster.clone(),
            issuer: policy.exact_member(leaf)?, old_member: policy.exact_member(hello.previous)? };
        let checkpoint = policy.sign_lost_member_checkpoint(&checkpoint, None, &self.group_signer(hello.room)?)?;
        let permit = self.recovery_proposal_permits.entry(scope)
            .or_insert_with(|| Arc::new(AtomicBool::new(true))).clone();
        Ok(IssuedLostMemberCheckpoint { checkpoint, permit })
    }

    pub(in crate::ordered_dialog::runtime2) fn check_lost_member_issuer_checkpoint(
        &self, scope: db::RecoveryScope, generation: u64, hello: &recovery::LostMemberProbe,
        subject: &recovery::LostMemberAdmission, checkpoint: Signed<recovery::LostMemberCheckpoint>,
        turn: &StreamTurn,
    ) -> Result<LostMemberIssuerProof> {
        ensure!(hello.peer == recovery::LostMemberProbePeer::Issuer);
        Self::check_lost_member_probe_binding(hello, subject, subject.endpoints)?;
        self.check_lost_member_probe_session(scope, generation, subject.endpoints[0], turn)?;
        let (room, prepared, _) = self.repository.restored_room_member(scope)?
            .context("Прежнее участие недоступно")?;
        let body = &prepared.policy().data;
        let policy = recovery::Policy::verify(prepared.policy(), prepared.receipts(), &body.members, body.creator, body.roster)?;
        let keys = self.repository.lost_member_keys(scope)?.context("Удостоверение участия изменилось")?;
        let candidate = &checkpoint.data;
        ensure!(keys.request() == hello.request && room.room == hello.room && policy.digest() == hello.policy
            && candidate.genesis == room.genesis_digest && room.leaf == Some(hello.previous)
            && candidate.old_member.leaf == hello.previous && candidate.head.epoch >= room.head.epoch
            && (candidate.head.epoch > room.head.epoch || candidate.head == room.head),
            "Показанный состав комнаты изменился");
        let (digest, _) = policy.check_lost_member_checkpoint(&checkpoint, None)?;
        Ok(LostMemberIssuerProof { checkpoint, digest, request: hello.request, scope, settings: generation })
    }
}
