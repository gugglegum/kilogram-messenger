//! Exact previous Holder-to-issuer request. The hello discloses a scoped
//! digest. It does not carry the claimant grant until the issuer has proved
//! its role on the connection using the existing recovery SessionProof.
use super::*;
use super::lost_member_holder_pending::PendingLostMemberIntroduction;
use crate::ordered_dialog::runtime2::recovery_readout::StreamTurn;
use kilogram_protocol::{recovery_room_v1 as recovery, recovery_route_v1::Address};

pub(in crate::ordered_dialog::runtime2) use recovery::RoomIssuerLookup;

#[derive(Clone, Eq, PartialEq)]
pub(in crate::ordered_dialog::runtime2) struct RoomIssuerLookupBinding {
    pub scope: db::RecoveryScope,
    pub generation: u64,
    pub side: recovery::Side,
    pub members: [recovery::Membership; 2],
    pub endpoints: [Id; 2],
    pub selected: recovery::SessionBinding,
}

fn claim_digest(claim: &Signed<recovery::LostMemberClaim>) -> Result<Id> {
    Ok(group::digest(b"kg/room-recovery/issuer-address-claim/v1", &group::encode(claim, group::MAX_CONTROL)?))
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn start_room_issuer_lookup(
        &self, scope: db::RecoveryScope, generation: u64, endpoint: Id, turn: &StreamTurn,
    ) -> Result<(RoomIssuerLookup, PendingLostMemberIntroduction)> {
        self.check_lost_member_probe_session(scope, generation, endpoint, turn)?;
        let asked = self.lost_member_introductions.lookup(scope, generation, now()?)
            .context("Запрос знакомства больше не выбран")?;
        let subject = &asked.claim.data.subject;
        let current = self.repository.group_record(subject.room)?.context("Комната недоступна")?;
        let pinned = self.repository.room_recovery_current_policy(subject.room)?.context("Политика комнаты изменилась")?;
        let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&current.roster, group::MAX_CONTROL)?);
        let policy = pinned.validate(&current, roster)?;
        let body = &pinned.policy.data;
        let live = self.repository.room_recovery_live_route(subject.room, body.creator)?.context("Маршрут издателя недоступен")?;
        ensure!(body.creator == asked.issuer && policy.digest() == asked.policy && live.own == body.holder
            && live.confirmed.iter().all(Option::is_some));
        let hello = RoomIssuerLookup { room: subject.room, previous: subject.previous, request: subject.request,
            policy: policy.digest(), paired: live.check(&policy)?, claim: claim_digest(&asked.claim)?,
            challenge: super::super::recovery_readout::challenge()? };
        Ok((hello, asked))
    }

    pub(in crate::ordered_dialog::runtime2) fn bind_room_issuer_lookup(
        &self, hello: RoomIssuerLookup, side: recovery::Side, expected: Option<db::RecoveryScope>,
        endpoint: Id, remote: Id, turn: &StreamTurn,
    ) -> Result<RoomIssuerLookupBinding> {
        turn.check()?;
        let current = self.repository.group_record(hello.room)?.context("Комната недоступна")?;
        let pinned = self.repository.room_recovery_current_policy(hello.room)?.context("Политика комнаты изменилась")?;
        let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&current.roster, group::MAX_CONTROL)?);
        let policy = pinned.validate(&current, roster)?;
        let body = &pinned.policy.data;
        let members = [policy.exact_member(body.holder)?, policy.exact_member(body.creator)?];
        let previous = policy.exact_member(hello.previous)?;
        let own = members[side.index()];
        let peer = members[1 - side.index()];
        let scope = db::RecoveryScope::Room { room: hello.room, leaf: own.leaf, revision: body.revision };
        let generation = self.repository.recovery_settings()?.generation;
        self.check_lost_member_probe_session(scope, generation, endpoint, turn)?;
        ensure!(expected.is_none_or(|value| value == scope)
            && hello.policy == policy.digest() && previous.leaf != body.creator && previous.leaf != body.holder
            && hello.claim != [0; 32] && hello.request != [0; 16] && hello.challenge != [0; 32]
            && current.phase == Phase::Active && current.pending.is_none() && current.conflict.is_none() && current.closure.is_none()
            && current.local.as_ref().is_some_and(|leaf| leaf.data.id == own.leaf && leaf.data.peer.device == own.device
                && leaf.data.peer.certificate == own.floor.digest && &leaf.data.peer.account == own.floor.authority.as_bytes()
                && current.roster.contains(leaf)),
            "Прежнее участие или полномочия комнаты изменились");
        let route = self.repository.room_recovery_live_route(hello.room, peer.leaf)?.context("Предварительный маршрут комнаты недоступен")?;
        ensure!(route.own == own.leaf && route.confirmed.iter().all(Option::is_some) && route.check(&policy)? == hello.paired);
        let selected = recovery::SessionBinding {
            room: hello.room, genesis: body.genesis, policy: policy.digest(), parent: current.head,
            request: hello.request, selected: group::digest(b"kg/room-recovery/issuer-address-request/v1",
                &group::encode(&(hello.room, hello.previous, hello.request, hello.policy, hello.paired, hello.claim), group::MAX_CONTROL)?),
            leaves: members.map(|row| row.leaf), purpose: recovery::Purpose::CoordinateMemberIssuerAddress,
        };
        let mut endpoints = [remote; 2];
        endpoints[side.index()] = endpoint;
        Ok(RoomIssuerLookupBinding { scope, generation, side, members, endpoints, selected })
    }

    fn current_room_issuer_lookup(
        &self, hello: RoomIssuerLookup, authority: &RoomIssuerLookupBinding, turn: &StreamTurn,
    ) -> Result<()> {
        let role = authority.side.index();
        let checked = self.bind_room_issuer_lookup(hello, authority.side, Some(authority.scope),
            authority.endpoints[role], authority.endpoints[1 - role], turn)?;
        ensure!(&checked == authority, "Граница знакомства с издателем изменилась");
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_room_issuer_lookup(
        &self, hello: RoomIssuerLookup, authority: &RoomIssuerLookupBinding,
        proof: recovery::SessionProof, turn: &StreamTurn,
    ) -> Result<Signed<recovery::SessionProof>> {
        self.current_room_issuer_lookup(hello, authority, turn)?;
        ensure!(proof.side == authority.side && proof.selected == authority.selected && proof.endpoints == authority.endpoints);
        Ok(proof.sign(&self.group_signer(hello.room)?, authority.members[proof.side.index()])?)
    }

    pub(in crate::ordered_dialog::runtime2) fn accept_room_issuer_lookup_proof(
        &self, hello: RoomIssuerLookup, authority: &RoomIssuerLookupBinding,
        expected: recovery::SessionProof, proof: &Signed<recovery::SessionProof>, turn: &StreamTurn,
    ) -> Result<()> {
        self.current_room_issuer_lookup(hello, authority, turn)?;
        ensure!(expected.side != authority.side && expected.selected == authority.selected && expected.endpoints == authority.endpoints);
        Ok(expected.verify(proof, authority.members[expected.side.index()])?)
    }

    pub(in crate::ordered_dialog::runtime2) fn claim_for_room_issuer_lookup(
        &self, hello: RoomIssuerLookup, authority: &RoomIssuerLookupBinding,
        requested: &PendingLostMemberIntroduction, expected: recovery::SessionProof,
        proof: &Signed<recovery::SessionProof>, turn: &StreamTurn,
    ) -> Result<()> {
        ensure!(authority.side == recovery::Side::Holder);
        self.accept_room_issuer_lookup_proof(hello, authority, expected, proof, turn)?;
        let pending = self.lost_member_introductions.lookup(authority.scope, authority.generation, now()?)
            .context("Запрос знакомства больше не выбран")?;
        ensure!(pending.same_claim(requested) && requested.until == pending.until
            && claim_digest(&requested.claim)? == hello.claim);
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn issue_member_address_after_lookup(
        &mut self, hello: RoomIssuerLookup, authority: &RoomIssuerLookupBinding,
        expected: recovery::SessionProof, proof: &Signed<recovery::SessionProof>,
        claim: &Signed<recovery::LostMemberClaim>, turn: &StreamTurn,
    ) -> Result<(Signed<recovery::LostMemberIssuerAddress>, std::sync::Arc<std::sync::atomic::AtomicBool>)> {
        ensure!(authority.side == recovery::Side::Other);
        self.accept_room_issuer_lookup_proof(hello, authority, expected, proof, turn)?;
        let subject = &claim.data.subject;
        ensure!(subject.room == hello.room && subject.previous == hello.previous && subject.request == hello.request
            && subject.policy == hello.policy && claim_digest(claim)? == hello.claim);
        let current = self.repository.group_record(hello.room)?.context("Комната недоступна")?;
        let pinned = self.repository.room_recovery_current_policy(hello.room)?.context("Политика комнаты изменилась")?;
        let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&current.roster, group::MAX_CONTROL)?);
        let policy = pinned.validate(&current, roster)?;
        let grant = policy.verify_lost_member_claim(subject, claim)?;
        let (candidate, _) = grant.active_credential()?;
        let (_, endpoint) = self.endpoint.as_ref().context("Адрес издателя недоступен")?;
        let address = if self.route.is_internet() {
            let relay = endpoint.relay_urls().next().context("Адрес ретранслятора недоступен")?;
            Address::Relay(group::Limited::new(relay.as_str().as_bytes().to_vec())?)
        } else {
            Address::Ip(group::Limited::new(endpoint.ip_addrs().filter(|row| row.ip().is_loopback()).take(2).copied().collect())?)
        };
        let wall = now()?;
        let value = recovery::LostMemberIssuerAddress { room: hello.room, policy: hello.policy,
            revision: pinned.policy.data.revision, previous: hello.previous, request: hello.request,
            candidate: *candidate.device_id().as_bytes(), issuer: authority.members[1].device,
            endpoint: *endpoint.id.as_bytes(), address, issued: wall,
            expires: wall.checked_add(120).context("Срок знакомства с издателем")? };
        kilogram_transport_iroh::recovery_stream::remote_address(&self.route, value.endpoint, &value.address)?;
        let signed = policy.sign_lost_member_issuer_address(value, subject, claim, None, wall, &self.group_signer(hello.room)?)?;
        let permit = self.recovery_proposal_permits.entry(authority.scope)
            .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))).clone();
        Ok((signed, permit))
    }
}
