//! Pre-loss route directions for the two explicitly prepared room members.
//! The introduction issuer does not run this exchange on either member's behalf.
use super::*;
use crate::ordered_dialog::runtime2::recovery_readout::StreamTurn;
use kilogram_identity::DeviceIdentity;
use kilogram_protocol::{recovery_room_v1 as recovery, recovery_route_v1::ReadKey};
use std::sync::atomic::Ordering;
use zeroize::Zeroizing;

#[derive(Clone)]
pub(in crate::ordered_dialog::runtime2) struct RoomPreparationTurn {
    pub room: Id,
    pub expected_policy: Id,
    pub local: Id,
    pub peer: Id,
    pub endpoint: Id,
    pub expires: u64,
}

impl Owner2 {
    fn prepared_room_route(
        &mut self,
        admission: &RoomPreparationTurn,
        turn: &StreamTurn,
    ) -> Result<(Record, recovery::VerifiedPolicy, u64)> {
        turn.check()?;
        let wall = now()?;
        ensure!(
            !self.stop.load(Ordering::Acquire)
                && !self.needs_reopen
                && wall < admission.expires
                && wall >= self.clock_high_water.load(Ordering::Acquire)
                && wall >= self.repository.account_profile()?.wall_high_water
                && self.local_scope_authorized
                && self.account_network_requested
                && self.route.lan().is_none()
                && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
                && self.endpoint.as_ref().is_some_and(|(_, addr)| addr.id.as_bytes() == &admission.endpoint)
                && !hooks::load()?.authority_read_failure,
            "Подготовка маршрута комнаты изменилась"
        );
        let record = self.repository.group_record(admission.room)?
            .context("Комната недоступна")?;
        let proof = self.repository.room_recovery_current_policy(admission.room)?
            .context("Подготовка комнаты недоступна")?;
        let displayed = self.repository.room_recovery_local_choice(admission.room)?
            .context("Согласие на подготовку комнаты недоступно")?;
        let identity = self.scoped_room_for(&record)?
            .context("Требуется контекстное участие в комнате")?;
        let pinned = &proof.policy.data;
        let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&record.roster, group::MAX_CONTROL)?);
        ensure!(
            record.phase == Phase::Active
                && record.head == pinned.head
                && record.local.as_ref() == Some(identity.local())
                && identity.local().data.id == admission.local
                && admission.local != admission.peer
                && [admission.local, admission.peer].contains(&pinned.holder)
                && displayed.policy == proof.policy
                && proof.receipts.contains(&displayed.own),
            "Участие в подготовке маршрута изменилось"
        );
        for id in [admission.local, admission.peer] {
            let member = identity.proof(id)?;
            let signed = pinned.members.iter().find(|row| row.leaf == id)
                .context("Участие в комнате больше не подтверждено")?;
            ensure!(
                record.roster.contains(member.leaf())
                    && member.leaf().data.peer.device == signed.device
                    && member.verify(record.kind()?, record.id(), record.creator())?.floor() == signed.floor,
                "Участие в комнате изменилось"
            );
        }
        let policy = recovery::Policy::verify(
            &proof.policy, &proof.receipts, &pinned.members, pinned.creator, roster,
        )?;
        ensure!(policy.digest() == admission.expected_policy, "Подготовленный состав изменился");
        Ok((record, policy, wall))
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_room_preparation_route(
        &mut self,
        admission: &RoomPreparationTurn,
        subject: &recovery::RoomRoute,
        turn: &StreamTurn,
    ) -> Result<Signed<recovery::RoomRoute>> {
        let (_, policy, _) = self.prepared_room_route(admission, turn)?;
        ensure!(
            subject.leaves.contains(&admission.local) && subject.leaves.contains(&admission.peer),
            "Маршрут относится к другому собеседнику"
        );
        let chosen = self.exact_room_publication(subject, admission)?;
        let own = subject.leaves.iter().position(|leaf| leaf == &admission.local)
            .context("Выбранный маршрут комнаты изменился")?;
        ensure!(chosen.read_key().commitment()? == subject.routes[own], "Ранее сохранённое направление изменилось");
        Ok(policy.sign_route(&self.group_signer(admission.room)?, admission.local, subject)?)
    }

    pub(in crate::ordered_dialog::runtime2) fn save_room_preparation_directions(
        &mut self,
        admission: &RoomPreparationTurn,
        pair: [Signed<recovery::RoomRoute>; 2],
        directions: [ReadKey; 2],
        action: Id,
        turn: &StreamTurn,
    ) -> Result<Signed<recovery::ReadyRoute>> {
        let (record, policy, wall) = self.prepared_room_route(admission, turn)?;
        let subject = &pair[0].data;
        ensure!(
            subject.leaves.contains(&admission.local) && subject.leaves.contains(&admission.peer),
            "Маршрут относится к другому собеседнику"
        );
        let chosen = self.exact_room_publication(subject, admission)?;
        let own = subject.leaves.iter().position(|leaf| leaf == &admission.local)
            .context("Выбранный маршрут комнаты изменился")?;
        ensure!(chosen.read_key() == &directions[own], "Ранее сохранённое направление изменилось");
        let state = db::groups::LiveRoomRoute::from_directions(admission.local, pair, directions, chosen.publisher(), &policy)?;
        let bound = state.check(&policy)?;
        if let Some(known) = self.repository.room_recovery_live_route(admission.room, admission.peer)?
            && known.pair[0].data.revision == state.pair[0].data.revision
        {
            ensure!(known.check(&policy)? == bound, "Прежний маршрут комнаты требует сверки");
        } else {
            let operation = db::AccountOperation::SaveLiveRoomRoute(Box::new(db::groups::SaveLiveRoomRoute {
                room: admission.room, expected_revision: record.revision, expected_route: None, state, wall,
            }));
            self.commit_room_recovery_work(action, wall, admission.expires, operation, turn)?;
        }
        let durable = self.repository.room_recovery_live_route(admission.room, admission.peer)?
            .context("Маршрут комнаты ещё не сохранён")?;
        ensure!(durable.check(&policy)? == bound, "Сохранённый маршрут комнаты изменился");
        Ok(policy.sign_route_ready(&self.group_signer(admission.room)?, admission.local, durable.pair.each_ref())?)
    }

    pub(in crate::ordered_dialog::runtime2) fn record_room_preparation_ready(
        &mut self,
        admission: &RoomPreparationTurn,
        peer: Signed<recovery::ReadyRoute>,
        action: Id,
        turn: &StreamTurn,
    ) -> Result<()> {
        let (record, policy, wall) = self.prepared_room_route(admission, turn)?;
        let mut state = self.repository.room_recovery_live_route(admission.room, admission.peer)?
            .context("Маршрут комнаты ещё не сохранён")?;
        state.check(&policy)?;
        let stamp = state.stamp()?;
        let own = state.role_index()?;
        policy.check_route_receipt(state.pair.each_ref(), admission.peer, &peer)?;
        let signer = self.group_signer(admission.room)?;
        state.confirmed[own] = Some(policy.sign_route_ready(&signer, admission.local, state.pair.each_ref())?);
        state.confirmed[1 - own] = Some(peer);
        let operation = db::AccountOperation::SaveLiveRoomRoute(Box::new(db::groups::SaveLiveRoomRoute {
            room: admission.room, expected_revision: record.revision, expected_route: Some(stamp), state, wall,
        }));
        self.commit_room_recovery_work(action, wall, admission.expires, operation, turn)
    }
}

pub(in crate::ordered_dialog::runtime2) fn fresh_room_publication() -> Result<(Zeroizing<Id>, ReadKey)> {
    let publisher = Zeroizing::new(shared_admin::random()?);
    let record = *DeviceIdentity::from_secret_bytes(*publisher).device_id().as_bytes();
    let route = ReadKey::new(record, shared_admin::random()?)?;
    Ok((publisher, route))
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn prepare_room_route_direction(
        &mut self,
        admission: &RoomPreparationTurn,
        template: &recovery::RoomRoute,
        turn: &StreamTurn,
    ) -> Result<ReadKey> {
        let (record, policy, wall) = self.prepared_room_route(admission, turn)?;
        ensure!(template.room == admission.room && template.policy == policy.digest()
            && template.head == record.head && template.request != [0; 16]
            && template.leaves.contains(&admission.local) && template.leaves.contains(&admission.peer),
            "Показанный маршрут комнаты изменился");
        let previous = self.repository.room_recovery_local_direction(
            admission.room, admission.local, admission.peer, policy.digest(),
            template.revision, template.request,
        )?;
        if let Some(previous) = previous {
            return Ok(previous.read_key().clone());
        }
        let (publisher, read) = fresh_room_publication()?;
        let direction = db::groups::RoomLocalDirection::from_durable_policy(
            admission.room, policy.digest(), template.revision, admission.local, admission.peer,
            template.request, read, publisher,
        )?;
        let operation = db::AccountOperation::SaveRoomLocalDirection(Box::new(db::groups::SaveRoomLocalDirection {
            expected_revision: record.revision, wall, direction,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall, admission.expires, operation, turn)?;
        let durable = self.repository.room_recovery_local_direction(
            admission.room, admission.local, admission.peer, policy.digest(),
            template.revision, template.request,
        )?.context("Маршрут ещё не сохранён")?;
        Ok(durable.read_key().clone())
    }

    fn exact_room_publication(
        &self,
        subject: &recovery::RoomRoute,
        admission: &RoomPreparationTurn,
    ) -> Result<db::groups::RoomLocalDirection> {
        Ok(self.repository.room_recovery_local_direction(
            admission.room, admission.local, admission.peer, subject.policy, subject.revision, subject.request,
        )?.context("Ранее выбранный маршрут недоступен")?)
    }
}

#[derive(Clone)]
pub(in crate::ordered_dialog::runtime2) struct RoomPreparationAuthority {
    pub admission: RoomPreparationTurn,
    pub selected: recovery::SessionBinding,
    pub endpoints: [Id; 2],
    pub side: recovery::Side,
    pub revision: u64,
    pub permit: super::recovery_policy::RoomPreparationPermit,
}

impl RoomPreparationAuthority {
    pub(in crate::ordered_dialog::runtime2) fn check(&self) -> Result<()> {
        self.permit.check(self.selected.parent)
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn admit_room_preparation(
        &mut self,
        hello: &recovery::EstablishRouteHello,
        local_endpoint: Id,
        remote_endpoint: Id,
        local_side: recovery::Side,
        guard: &StreamTurn,
    ) -> Result<RoomPreparationAuthority> {
        let own = &hello.introductions[local_side.index()].data;
        let peer = &hello.introductions[1 - local_side.index()].data;
        let mut endpoints = [remote_endpoint; 2];
        endpoints[local_side.index()] = local_endpoint;
        let admission = RoomPreparationTurn {
            room: own.room,
            expected_policy: own.policy,
            local: own.member,
            peer: peer.member,
            endpoint: local_endpoint,
            expires: own.expires.min(peer.expires),
        };
        let (record, policy, wall) = self.prepared_room_route(&admission, guard)?;
        let permit = self.active_room_preparation(record.id(), record.head, wall)
            .context("Разрешите подготовку этой комнаты")?.clone();
        let selected = policy.check_establish_route(hello, endpoints, wall)?;
        let pinned = self.repository.room_recovery_current_policy(record.id())?
            .context("Текущая политика комнаты недоступна")?;
        Ok(RoomPreparationAuthority {
            admission, selected, endpoints, side: local_side, revision: pinned.policy.data.revision, permit,
        })
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_room_preparation_session(
        &mut self,
        authority: &RoomPreparationAuthority,
        local: recovery::SessionProof,
        turn: &StreamTurn,
    ) -> Result<Signed<recovery::SessionProof>> {
        authority.check()?;
        let (_, policy, _) = self.prepared_room_route(&authority.admission, turn)?;
        ensure!(local.selected == authority.selected && local.endpoints == authority.endpoints
            && local.side == authority.side, "Показанный маршрут комнаты изменился");
        let local_member = policy.exact_member(authority.admission.local)?;
        Ok(local.sign(&self.group_signer(authority.admission.room)?, local_member)?)
    }

    pub(in crate::ordered_dialog::runtime2) fn verify_room_preparation_session(
        &mut self,
        authority: &RoomPreparationAuthority,
        expected: recovery::SessionProof,
        peer: Signed<recovery::SessionProof>,
        turn: &StreamTurn,
    ) -> Result<()> {
        authority.check()?;
        let (_, policy, _) = self.prepared_room_route(&authority.admission, turn)?;
        ensure!(expected.selected == authority.selected && expected.endpoints == authority.endpoints
            && expected.side != authority.side, "Показанный маршрут комнаты изменился");
        let peer_member = policy.exact_member(authority.admission.peer)?;
        Ok(expected.verify(&peer, peer_member)?)
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn sign_room_introduction(
        &mut self,
        value: recovery::Introduction,
        turn: &StreamTurn,
    ) -> Result<Signed<recovery::Introduction>> {
        let admission = RoomPreparationTurn {
            room: value.room,
            expected_policy: value.policy,
            local: value.member,
            peer: value.counterpart,
            endpoint: value.endpoint,
            expires: value.expires,
        };
        let (_, policy, wall) = self.prepared_room_route(&admission, turn)?;
        let address = self.endpoint.as_ref().context("Устройство пока недоступно")?;
        match &value.address {
            kilogram_protocol::recovery_route_v1::Address::Ip(sockets) => {
                ensure!(!sockets.is_empty()
                    && sockets.iter().all(|socket| address.1.ip_addrs().any(|known| known == socket)),
                    "Адрес для подготовки изменился");
            }
            kilogram_protocol::recovery_route_v1::Address::Relay(url) => {
                ensure!(address.1.relay_urls().any(|known| known.as_str().as_bytes() == &**url),
                    "Ретранслятор для подготовки изменился");
            }
        }
        kilogram_transport_iroh::recovery_stream::remote_address(&self.route, value.endpoint, &value.address)?;
        Ok(policy.sign_introduction(value, &self.group_signer(admission.room)?, wall)?)
    }

    pub(in crate::ordered_dialog::runtime2) fn room_introduction_target(
        &mut self,
        hello: &recovery::EstablishRouteHello,
        turn: &StreamTurn,
    ) -> Result<iroh::EndpointAddr> {
        let local = hello.initiator;
        let own = &hello.introductions[local.index()].data;
        let other = &hello.introductions[1 - local.index()].data;
        self.admit_room_preparation(hello, own.endpoint, other.endpoint, local, turn)?;
        kilogram_transport_iroh::recovery_stream::remote_address(&self.route, other.endpoint, &other.address)
    }
}
