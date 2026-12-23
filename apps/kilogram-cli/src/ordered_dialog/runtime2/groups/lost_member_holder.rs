//! A holder introduces one proved former member to the current issuer.
//! The issuer authenticates the same former seat on the following connection.
use super::{lost_member_holder_pending::PendingLostMemberIntroduction, *};
use crate::ordered_dialog::runtime2::recovery_readout::StreamTurn;
use kilogram_protocol::recovery_room_v1 as recovery;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

pub(in crate::ordered_dialog::runtime2) struct MemberIntroductionReply {
    pub introduction: Option<recovery::LostMemberIssuerIntroduction>,
    permit: Arc<AtomicBool>,
}

impl MemberIntroductionReply {
    pub fn check(&self) -> Result<()> {
        ensure!(self.permit.load(Ordering::Acquire), "Разрешение вернуть участие изменилось");
        Ok(())
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn observe_member_introduction_claim(
        &mut self, hello: &recovery::LostMemberProbe, subject: &recovery::LostMemberAdmission,
        claimant: Signed<recovery::LostMemberClaim>, endpoints: [Id; 2], turn: &StreamTurn,
    ) -> Result<MemberIntroductionReply> {
        ensure!(hello.peer == recovery::LostMemberProbePeer::Holder);
        Self::check_lost_member_probe_binding(hello, subject, endpoints)?;
        let (row, policy, scope, _) = self.current_lost_member_responder(hello, endpoints[1], turn)?;
        policy.verify_lost_member_claim(subject, &claimant)?;
        let pinned = self.repository.room_recovery_current_policy(row.id())?.context("Политика комнаты изменилась")?;
        let issuer = pinned.policy.data.creator;
        let settings = self.repository.recovery_settings()?.generation;
        let wall = now()?;
        let current = self.lost_member_introductions.observe(scope, settings, issuer, policy.digest(), claimant, wall)?;
        let introduction = if let Some(address) = current.endpoint {
            Some(policy.countersign_lost_member_introduction(
                address, &current.claim.data.subject, &current.claim, None, wall, &self.group_signer(hello.room)?,
            )?)
        } else {
            None
        };
        let permit = self.recovery_proposal_permits.entry(scope)
            .or_insert_with(|| Arc::new(AtomicBool::new(true))).clone();
        Ok(MemberIntroductionReply { introduction, permit })
    }

    pub(in crate::ordered_dialog::runtime2) fn resolve_member_issuer_introduction(
        &self, scope: db::RecoveryScope, generation: u64,
        hello: &recovery::LostMemberProbe, own: Id, claimant: &Signed<recovery::LostMemberClaim>,
        introduction: &recovery::LostMemberIssuerIntroduction, turn: &StreamTurn,
    ) -> Result<iroh::EndpointAddr> {
        ensure!(hello.peer == recovery::LostMemberProbePeer::Holder);
        self.check_lost_member_probe_session(scope, generation, own, turn)?;
        let (room, ready, _) = self.repository.restored_room_member(scope)?
            .context("Прежнее участие недоступно")?;
        let old = &ready.policy().data;
        let policy = recovery::Policy::verify(ready.policy(), ready.receipts(), &old.members, old.creator, old.roster)?;
        let key = self.repository.lost_member_keys(scope)?.context("Удостоверение участия изменилось")?;
        let subject = &claimant.data.subject;
        ensure!(room.room == hello.room && room.leaf == Some(hello.previous)
            && hello.policy == policy.digest() && key.request() == hello.request
            && key.grant()?.encode()?.as_slice() == &claimant.data.grant[..]
            && subject.endpoints[0] == own && subject.challenges[0] == hello.challenge,
            "Показанное участие изменилось");
        policy.verify_lost_member_introduction(introduction, subject, claimant, None, now()?)?;
        Ok(kilogram_transport_iroh::recovery_stream::remote_address(
            &self.route, introduction.issuer.data.endpoint, &introduction.issuer.data.address,
        )?)
    }

    pub(in crate::ordered_dialog::runtime2) fn retain_member_issuer_introduction(
        &mut self, asked: &PendingLostMemberIntroduction, address: Signed<recovery::LostMemberIssuerAddress>,
        own_endpoint: Id, turn: &StreamTurn,
    ) -> Result<()> {
        self.check_lost_member_probe_session(asked.scope, asked.generation, own_endpoint, turn)?;
        let room = asked.claim.data.subject.room;
        let record = self.repository.group_record(room)?.context("Комната недоступна")?;
        let pinned = self.repository.room_recovery_current_policy(room)?.context("Политика комнаты изменилась")?;
        let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&record.roster, group::MAX_CONTROL)?);
        let policy = pinned.validate(&record, roster)?;
        let body = &pinned.policy.data;
        let wall = now()?;
        ensure!(body.creator == asked.issuer && policy.digest() == asked.policy
            && Some(asked.scope) == record.local.as_ref().map(|leaf| db::RecoveryScope::Room {
                room, leaf: leaf.data.id, revision: body.revision,
            }) && record.phase == Phase::Active && record.conflict.is_none() && record.pending.is_none()
            && record.closure.is_none(), "Полномочия комнаты изменились");
        // This verifies the actual issuer signature, exact admitted request,
        // candidate credential and expiry before retaining its routing hint.
        // The next claimant turn binds its own fresh signed claim separately.
        policy.countersign_lost_member_introduction(
            address.clone(), &asked.claim.data.subject, &asked.claim, None, wall, &self.group_signer(room)?,
        )?;
        self.lost_member_introductions.retain_issuer_reply(asked, address, wall)
    }
}
