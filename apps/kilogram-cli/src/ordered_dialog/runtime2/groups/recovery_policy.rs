//! Current authenticated room participation shared by preparation and by
//! holder/reader admission. No ordinary carrier is created by this read.
use super::*;
use kilogram_protocol::recovery_room_v1 as recovery;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

const ROOM_PREPARATION_WINDOW: u64 = 10 * 60;

#[derive(Clone)]
pub(in crate::ordered_dialog::runtime2) struct RoomPreparationPermit {
    action: Id,
    head: Head,
    from: u64,
    until: u64,
    valid: Arc<AtomicBool>,
}

impl RoomPreparationPermit {
    fn current(&self, head: Head, wall: u64) -> bool {
        self.head == head && (self.from..self.until).contains(&wall)
            && self.valid.load(Ordering::Acquire)
    }

    pub(in crate::ordered_dialog::runtime2) fn check(&self, head: Head) -> Result<()> {
        ensure!(self.current(head, now()?), "Разрешение на подготовку комнаты изменилось");
        Ok(())
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn active_room_preparation(&self, room: Id, head: Head, wall: u64) -> Option<&RoomPreparationPermit> {
        self.room_preparation_permits.get(&room).filter(|permit| permit.current(head, wall))
    }

    pub(in crate::ordered_dialog::runtime2) fn room_preparation_deadline(&self) -> Option<u64> {
        self.room_preparation_permits.values().map(|permit| permit.until).min()
    }

    pub(in crate::ordered_dialog::runtime2) fn room_preparation_listener_needed(&mut self, wall: u64) -> bool {
        let repository = &self.repository;
        self.room_preparation_permits.retain(|room, permit| {
            let current = permit.current(permit.head, wall)
                && repository.group_record(*room).is_ok_and(|record| record.is_some_and(|record|
                    record.phase == Phase::Active && record.head == permit.head));
            if !current { permit.valid.store(false, Ordering::Release); }
            current
        });
        !self.room_preparation_permits.is_empty()
    }

    pub(in crate::ordered_dialog::runtime2) fn stop_room_preparation(&mut self, room: Id) {
        if let Some(permit) = self.room_preparation_permits.remove(&room) {
            permit.valid.store(false, Ordering::Release);
        }
    }

    pub(in crate::ordered_dialog::runtime2) fn clear_room_preparation(&mut self) {
        for permit in std::mem::take(&mut self.room_preparation_permits).into_values() {
            permit.valid.store(false, Ordering::Release);
        }
    }

    fn set_room_preparation_permit(&mut self, room: Id, head: Head, wall: u64, action: Id) -> Result<()> {
        let until = wall.checked_add(ROOM_PREPARATION_WINDOW).context("Срок подготовки комнаты")?;
        self.room_preparation_listener_needed(wall);
        ensure!(self.room_preparation_permits.contains_key(&room)
            || self.room_preparation_permits.len() < db::groups::ACTIVE_LIMIT,
            "Достигнут предел подготовки комнат");
        self.stop_room_preparation(room);
        self.room_preparation_permits.insert(room, RoomPreparationPermit {
            action, head, from: wall, until, valid: Arc::new(AtomicBool::new(true)),
        });
        self.catalogue_changes.send_replace(());
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn allow_room_preparation(
        &mut self, room: Id, head: Head, previous: Option<Id>, allowed: bool, action: Id,
    ) -> Result<()> {
        if !allowed {
            ensure!(self.room_preparation_permits.get(&room).is_some_and(|permit|
                permit.head == head && Some(permit.action) == previous),
                "Разрешение на подготовку комнаты изменилось");
            self.stop_room_preparation(room);
            self.catalogue_changes.send_replace(());
            return Ok(());
        }
        let wall = now()?;
        let basis = self.recovery_room_basis(room, wall)?;
        ensure!(basis.current.head == head
            && self.account_network_requested && self.route.lan().is_none()
            && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
            && self.active_room_preparation(room, head, wall).map(|permit| permit.action) == previous,
            "Разрешение на подготовку комнаты изменилось");
        self.set_room_preparation_permit(room, head, wall, action)
    }
}

struct RoomPolicyBasis {
    current: Record,
    own: Id,
    creator: Id,
    kind: recovery::Kind,
    members: group::Limited<recovery::Membership, { group::MEMBERS }>,
    roster: Id,
    genesis: Id,
    opening: kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin,
}

impl Owner2 {
    fn recovery_room_basis(&mut self, room: Id, wall: u64) -> Result<RoomPolicyBasis> {
        ensure!(
            !self.stop.load(Ordering::Acquire)
                && !self.needs_reopen
                && self.local_scope_authorized
                && wall >= self.clock_high_water.load(Ordering::Acquire)
                && !hooks::load()?.authority_read_failure,
            "Участие в комнате больше не подтверждено"
        );
        let current = self
            .repository
            .group_record(room)?
            .context("Комната недоступна")?;
        ensure!(
            current.phase == Phase::Active,
            "Комната больше недоступна для восстановления"
        );
        let kind = current.kind()?;
        let identity = self
            .scoped_room_for(&current)?
            .context("Требуется контекстное участие в комнате")?;
        let own = current
            .local
            .as_ref()
            .filter(|local| *local == identity.local() && current.roster.contains(local))
            .context("Участие в комнате изменилось")?
            .data
            .id;
        let creator = current
            .roster
            .iter()
            .find(|leaf| leaf.data.peer == current.creator())
            .context("Текущий создатель недоступен")?
            .data
            .id;
        let mut members = Vec::with_capacity(current.roster.len());
        let mut grants = Vec::with_capacity(current.roster.len());
        for leaf in &*current.roster {
            let proof = identity.proof(leaf.data.id)?;
            ensure!(proof.leaf() == leaf, "Состав комнаты изменился");
            let grant = proof.verify(kind, room, current.creator())?;
            grants.push(group::Limited::new(grant.encode()?)?);
            members.push(recovery::Membership {
                leaf: leaf.data.id,
                device: leaf.data.peer.device,
                floor: grant.floor(),
            });
        }
        identity.verify_roster(kind, room, current.creator(), &current.roster)?;
        let roster = group::digest(
            b"kg/room-recovery/roster/v1",
            &group::encode(&current.roster, group::MAX_CONTROL)?,
        );
        let genesis = current.genesis_digest()?;
        let opening = kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin {
            room, genesis_digest: genesis, kind: kind.into(), title: current.title().to_owned(),
            head: current.head, creator: current.creator(), roster: current.roster.clone(),
            grants: group::Limited::new(grants)?,
        };
        let kind = if kind == Kind::Channel {
            recovery::Kind::Channel
        } else {
            recovery::Kind::Group
        };
        let members = group::Limited::new(members)?;
        Ok(RoomPolicyBasis {
            current,
            own,
            creator,
            kind,
            members,
            roster,
            genesis,
            opening,
        })
    }
}

impl RoomPolicyBasis {
    fn proposed(&self, revision: u64, holder: Id, allow_cut: bool, signer: &kilogram_identity::DeviceIdentity)
        -> Result<recovery::Policy> {
        ensure!(
            self.own == self.creator
                && self.creator != holder
                && revision != 0
                && self.members.iter().any(|entry| entry.leaf == holder),
            "Выбранный хранитель больше недоступен"
        );
        Ok(recovery::Policy {
            room: self.current.id(),
            genesis: self.genesis,
            opening: Box::new(self.opening.clone().sign_anchor(signer)?),
            kind: self.kind,
            revision,
            head: self.current.head,
            roster: self.roster,
            members: self.members.clone(),
            creator: self.creator,
            holder,
            allow_cut,
        })
    }

    fn check(&self, policy: &recovery::Policy) -> Result<()> {
        ensure!(
            policy.room == self.current.id()
                && policy.genesis == self.genesis
                && policy.opening.data == self.opening
                && policy.kind == self.kind
                && policy.head == self.current.head
                && policy.roster == self.roster
                && policy.members == self.members
                && policy.creator == self.creator
                && policy.holder != self.creator
                && self.members.iter().any(|entry| entry.leaf == policy.holder),
            "Состав или показанная политика восстановления изменились"
        );
        Ok(())
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn propose_room_recovery_policy(
        &mut self,
        room: Id,
        head: group::Head,
        revision: u64,
        holder: Id,
        allow_cut: bool,
    ) -> Result<group::Signed<recovery::Policy>> {
        let basis = self.recovery_room_basis(room, now()?)?;
        ensure!(basis.current.head == head, "Состав комнаты изменился");
        let signer = self.group_signer(room)?;
        let policy = basis.proposed(revision, holder, allow_cut, &signer)?;
        Ok(policy.propose(&signer)?)
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_room_recovery_policy(
        &mut self,
        expected: Id,
        proposal: &group::Signed<recovery::Policy>,
        action: Id,
    ) -> Result<group::Signed<recovery::PolicyReceipt>> {
        let room = proposal.data.room;
        let wall = now()?;
        let basis = self.recovery_room_basis(room, wall)?;
        basis.check(&proposal.data)?;
        ensure!(self.room_recovery_policy_display(proposal)? == expected,
            "Показанная политика восстановления изменилась");
        let signed = recovery::Policy::approve(proposal, &self.group_signer(room)?, basis.own, basis.current.head, basis.roster)?;
        if let Some(previous) = self.repository.room_recovery_local_choice(room)?
            && previous.policy == *proposal && previous.own == signed
        {
            return Ok(previous.own);
        }
        let operation = db::AccountOperation::SaveRoomPolicyChoice(Box::new(db::groups::SaveRoomPolicyChoice {
            current_revision: basis.current.revision, wall,
            choice: db::groups::RoomPolicyChoice { policy: proposal.clone(), own: signed.clone() },
        }));
        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let generation = self.repository.generation();
        let result = self.repository.account_commit(generation, action, operation, &mut || {
            if stop.load(Ordering::Acquire)
                || now().map_or(true, |at| at < wall || at < clock.load(Ordering::Acquire))
                || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
            {
                return Err(db::Error::PolicyRejected("room recovery approval no longer current"));
            }
            Ok(())
        });
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        result?;
        let retained = self.repository.room_recovery_local_choice(room)?.context("Подтверждение политики ещё не сохранено")?;
        ensure!(retained.policy == *proposal && retained.own == signed, "Показанная политика изменилась");
        Ok(retained.own)
    }

    pub(in crate::ordered_dialog::runtime2) fn room_recovery_policy_display(
        &self,
        proposal: &group::Signed<recovery::Policy>,
    ) -> Result<Id> {
        Ok(group::digest(b"kg/room-recovery/display-policy/v1", &group::encode(proposal, group::MAX_CONTROL)?))
    }

    #[cfg(test)]
    pub(in crate::ordered_dialog::runtime2) fn save_room_recovery_policy_exact(
        &mut self,
        proof: db::groups::RecoveryPolicyProof,
        action: Id,
    ) -> Result<()> {
        let room = proof.policy.data.room;
        let wall = now()?;
        let basis = self.recovery_room_basis(room, wall)?;
        basis.check(&proof.policy.data)?;
        recovery::Policy::verify(&proof.policy, &proof.receipts, &basis.members, basis.creator, basis.roster)?;
        let operation = db::AccountOperation::SaveRoomRecoveryPolicy(Box::new(db::groups::SaveRecoveryPolicy {
            room, expected_revision: basis.current.revision, proof, wall,
        }));
        let generation = self.repository.generation();
        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let result = self.repository.account_commit(generation, action, operation, &mut || {
            if stop.load(Ordering::Acquire)
                || now().map_or(true, |current| current < wall || current < clock.load(Ordering::Acquire))
                || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
            {
                return Err(db::Error::PolicyRejected("room recovery preparation no longer current"));
            }
            Ok(())
        });
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        result?;
        self.catalogue_changes.send_replace(());
        Ok(())
    }
}

impl Owner2 {
    /// Validate an offered policy against the receiver's actual room before
    /// keeping it for a local explicit decision. No receipt is created here.
    pub(in crate::ordered_dialog::runtime2) fn observe_room_policy(
        &mut self,
        proposal: Signed<recovery::Policy>,
        action: Id,
        turn: &crate::ordered_dialog::runtime2::recovery_readout::StreamTurn,
    ) -> Result<()> {
        let wall = now()?;
        let basis = self.recovery_room_basis(proposal.data.room, wall)?;
        basis.check(&proposal.data)?;
        let creator = basis.current.creator().device;
        recovery::Policy::check_proposal(&proposal, creator)?;
        let retained = self.repository.room_policy_progress(basis.current.id())?;
        if retained.as_ref().is_some_and(|old| old.proposal == proposal) {
            return Ok(());
        }
        let progress = db::groups::RoomPolicyProgress {
            proposal, received: Default::default(), installed: Default::default(),
        };
        self.store_room_policy_progress(basis.current.revision, wall, progress, action, turn)
    }

    /// The caller proved the requesting creator on a fresh scoped room
    /// session. Return only the stored local choice for the displayed policy.
    pub(in crate::ordered_dialog::runtime2) fn read_room_policy_vote(
        &mut self,
        proposal: &Signed<recovery::Policy>,
    ) -> Result<Option<Signed<recovery::PolicyReceipt>>> {
        let basis = self.recovery_room_basis(proposal.data.room, now()?)?;
        basis.check(&proposal.data)?;
        let retained = self.repository.room_recovery_local_choice(proposal.data.room)?;
        Ok(retained.filter(|choice| choice.policy == *proposal).map(|choice| choice.own))
    }

    pub(in crate::ordered_dialog::runtime2) fn record_room_policy_vote(
        &mut self,
        proposal: &Signed<recovery::Policy>,
        remote_leaf: Id,
        receipt: Signed<recovery::PolicyReceipt>,
        action: Id,
        turn: &crate::ordered_dialog::runtime2::recovery_readout::StreamTurn,
    ) -> Result<Option<db::groups::RecoveryPolicyProof>> {
        let wall = now()?;
        let basis = self.recovery_room_basis(proposal.data.room, wall)?;
        basis.check(&proposal.data)?;
        ensure!(basis.own == basis.creator, "Назначение создателя изменилось");
        let member = basis.members.iter().find(|row| row.leaf == remote_leaf)
            .context("Участие в комнате больше не подтверждено")?;
        ensure!(receipt.data.leaf == remote_leaf, "Подтверждение относится к другому месту");
        recovery::Policy::check_local_approval(
            proposal, &receipt, basis.current.creator().device, member.device,
        )?;
        let own = self.read_room_policy_vote(proposal)?.context("Согласие создателя ещё не сохранено")?;
        let previous = self.repository.room_policy_progress(proposal.data.room)?
            .context("Предложение не сохранено")?;
        ensure!(previous.proposal == *proposal, "Предложение изменилось");
        let mut received = previous.received.to_vec();
        for candidate in [own, receipt] {
            if let Some(known) = received.iter().find(|row| row.data.leaf == candidate.data.leaf) {
                ensure!(known == &candidate, "Подтверждение политики изменилось");
            } else {
                received.push(candidate);
            }
        }
        received.sort_by_key(|row| row.data.leaf);
        let progress = db::groups::RoomPolicyProgress {
            proposal: proposal.clone(), received: group::Limited::new(received)?,
            installed: previous.installed,
        };
        let completed = progress.assembled()?;
        self.store_room_policy_progress(basis.current.revision, wall, progress, action, turn)?;
        Ok(completed)
    }

    fn install_room_coordination_policy(
        &mut self,
        proof: db::groups::RecoveryPolicyProof,
        turn: &crate::ordered_dialog::runtime2::recovery_readout::StreamTurn,
    ) -> Result<()> {
        let wall = now()?;
        let basis = self.recovery_room_basis(proof.policy.data.room, wall)?;
        basis.check(&proof.policy.data)?;
        recovery::Policy::verify(&proof.policy, &proof.receipts, &basis.members, basis.creator, basis.roster)?;
        let room = basis.current.id();
        if self.repository.room_recovery_current_policy(room)?
            .is_some_and(|known| known.policy == proof.policy && known.receipts == proof.receipts)
        {
            return Ok(());
        }
        self.revoke_room_recovery_dispatches(room);
        let work = db::AccountOperation::SaveRoomRecoveryPolicy(Box::new(db::groups::SaveRecoveryPolicy {
            room, expected_revision: basis.current.revision, proof, wall,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall,
            wall.checked_add(15).context("Срок подготовки комнаты")?, work, turn)
    }

    fn mark_room_policy_installed(
        &mut self,
        proposal: &Signed<recovery::Policy>,
        member: Id,
        turn: &crate::ordered_dialog::runtime2::recovery_readout::StreamTurn,
    ) -> Result<()> {
        let wall = now()?;
        let basis = self.recovery_room_basis(proposal.data.room, wall)?;
        basis.check(&proposal.data)?;
        ensure!(basis.own == basis.creator, "Назначение создателя изменилось");
        let mut current = self.repository.room_policy_progress(proposal.data.room)?
            .context("Подготовка комнаты недоступна")?;
        ensure!(current.proposal == *proposal && current.assembled()?.is_some()
            && current.proposal.data.members.iter().any(|entry| entry.leaf == member),
            "Подтверждённое участие изменилось");
        if current.installed.contains(&member) { return Ok(()); }
        let mut installed = current.installed.into_vec();
        installed.push(member);
        installed.sort_unstable();
        current.installed = group::Limited::new(installed)?;
        self.store_room_policy_progress(basis.current.revision, wall, current, shared_admin::random()?, turn)
    }

    fn store_room_policy_progress(
        &mut self,
        expected_revision: u64,
        wall: u64,
        progress: db::groups::RoomPolicyProgress,
        action: Id,
        turn: &crate::ordered_dialog::runtime2::recovery_readout::StreamTurn,
    ) -> Result<()> {
        let operation = db::AccountOperation::SaveRoomPolicyProgress(Box::new(db::groups::SaveRoomPolicyProgress {
            expected_revision, wall, progress,
        }));
        self.commit_room_recovery_work(
            action, wall, wall.checked_add(15).context("Срок подготовки комнаты")?, operation, turn,
        )
    }
}

impl Owner2 {
    /// Resolve scope and peer identity from the installed room carrier.
    /// The caller can dial only its currently verified Direct locator.
    pub(in crate::ordered_dialog::runtime2) fn room_policy_carrier(
        &mut self,
        room: Id,
        head: group::Head,
        peer_id: Id,
        wall: u64,
    ) -> Result<(iroh::EndpointAddr, u64)> {
        let basis = self.recovery_room_basis(room, wall)?;
        ensure!(basis.current.head == head && basis.own != peer_id
            && [basis.own, peer_id].contains(&basis.creator),
            "Выбранное участие в комнате изменилось");
        let identity = self.scoped_room_for(&basis.current)?
            .context("Контекстное участие в комнате недоступно")?;
        let leaf = identity.proof(peer_id)?.leaf();
        let (contact, carrier_expiry) = identity.carrier(leaf.data.peer.device)
            .context("Подтверждённое соединение с участником недоступно")?;
        let ordinal = self.repository.resolve_context(contact)?.ordinal();
        let (snapshot, authority) = self.require(ordinal, false)?;
        let remote = snapshot.context_ref.context("Переписка изменилась")?;
        let direct_peer = peer(&authority.peers[usize::from(1 - snapshot.head.role)]);
        let live_member = self.room_peer_on(&basis.current, ordinal, direct_peer)?;
        ensure!(remote == contact && live_member == Some(leaf.data.peer),
            "Подтверждённый участник этой переписки изменился");
        let expiry = carrier_expiry.min(authority.consent.interval().1);
        ensure!(wall < expiry, "Срок соединения с участником истёк");
        let locator = snapshot.spec.peer_locator.as_deref().map(wire::ParsedRuntimeLocator2::parse).transpose()?
            .context("Адрес участника пока недоступен")?;
        ensure!((locator.fields().not_before..locator.fields().expires).contains(&wall),
            "Адрес участника устарел");
        Ok((self.route.remote(&locator)?, expiry.min(locator.fields().expires)))
    }
}

use crate::ordered_dialog::runtime2::recovery_readout::StreamTurn;

#[derive(Clone)]
pub(in crate::ordered_dialog::runtime2) struct RoomCoordinationAuthority {
    pub selected: recovery::SessionBinding,
    pub local: recovery::Side,
    pub endpoints: [Id; 2],
    pub expires: u64,
    permit: RoomPreparationPermit,
}

impl RoomCoordinationAuthority {
    pub(in crate::ordered_dialog::runtime2) fn check(&self) -> Result<()> {
        let wall = now()?;
        ensure!(wall < self.expires && self.permit.current(self.selected.parent, wall),
            "Разрешение на подготовку комнаты изменилось");
        Ok(())
    }
}

pub(in crate::ordered_dialog::runtime2) struct RoomCoordinationDial {
    pub address: iroh::EndpointAddr,
    pub hello: recovery::RoomCoordinationHello,
    pub expires: u64,
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn admit_room_coordination(
        &mut self,
        hello: &recovery::RoomCoordinationHello,
        local: recovery::Side,
        endpoint: Id,
        remote: Id,
        turn: &StreamTurn,
    ) -> Result<RoomCoordinationAuthority> {
        turn.check()?;
        let wall = now()?;
        let subject = &hello.proposal.data;
        let basis = self.recovery_room_basis(subject.room, wall)?;
        basis.check(subject)?;
        let permit = self.active_room_preparation(subject.room, subject.head, wall)
            .context("Разрешите подготовку этой комнаты")?.clone();
        ensure!(self.account_network_requested
            && self.route.lan().is_none()
            && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
            && self.endpoint.as_ref().is_some_and(|(_, addr)| addr.id.as_bytes() == &endpoint),
            "Подтверждённое соединение с участником изменилось");
        let creator = basis.members.iter().find(|row| row.leaf == subject.creator).copied()
            .context("Действующий создатель недоступен")?;
        let recipient = basis.members.iter().find(|row| row.leaf == hello.recipient).copied()
            .context("Участник комнаты недоступен")?;
        let members = [creator, recipient];
        ensure!(members[local.index()].leaf == basis.own,
            "Показанная политика относится к другому месту");
        let (carrier, expires) = self.room_policy_carrier(
            subject.room, subject.head, members[1 - local.index()].leaf, wall,
        )?;
        ensure!(carrier.id.as_bytes() == &remote, "Адрес участника изменился");
        let mut endpoints = [remote; 2];
        endpoints[local.index()] = endpoint;
        let selected = hello.session_binding(creator, recipient)?;
        Ok(RoomCoordinationAuthority { selected, local, endpoints, expires: expires.min(permit.until), permit })
    }

    fn assert_room_coordination(
        &mut self,
        hello: &recovery::RoomCoordinationHello,
        admitted: &RoomCoordinationAuthority,
        session: &recovery::SessionProof,
        turn: &StreamTurn,
    ) -> Result<RoomPolicyBasis> {
        admitted.check()?;
        let current = self.admit_room_coordination(
            hello, admitted.local, admitted.endpoints[admitted.local.index()],
            admitted.endpoints[1 - admitted.local.index()], turn,
        )?;
        ensure!(current.selected == admitted.selected && current.permit.action == admitted.permit.action
            && session.selected == admitted.selected && session.endpoints == admitted.endpoints
            && now()? < admitted.expires,
            "Показанная политика восстановления изменилась");
        self.recovery_room_basis(admitted.selected.room, now()?)
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_room_coordination(
        &mut self,
        hello: &recovery::RoomCoordinationHello,
        admitted: &RoomCoordinationAuthority,
        local: recovery::SessionProof,
        turn: &StreamTurn,
    ) -> Result<Signed<recovery::SessionProof>> {
        let basis = self.assert_room_coordination(hello, admitted, &local, turn)?;
        ensure!(local.side == admitted.local, "Выбранная роль комнаты изменилась");
        let own = basis.members.iter().find(|member| member.leaf == basis.own).copied()
            .context("Участие в комнате больше не подтверждено")?;
        Ok(local.sign(&self.group_signer(admitted.selected.room)?, own)?)
    }

    pub(in crate::ordered_dialog::runtime2) fn verify_room_coordination(
        &mut self,
        hello: &recovery::RoomCoordinationHello,
        admitted: &RoomCoordinationAuthority,
        remote: recovery::SessionProof,
        received: &Signed<recovery::SessionProof>,
        turn: &StreamTurn,
    ) -> Result<()> {
        let basis = self.assert_room_coordination(hello, admitted, &remote, turn)?;
        ensure!(admitted.local != remote.side, "Роль участника изменилась");
        let other = admitted.selected.leaves[remote.side.index()];
        let peer = basis.members.iter().find(|member| member.leaf == other).copied()
            .context("Участие в комнате больше не подтверждено")?;
        Ok(remote.verify(received, peer)?)
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn respond_to_room_coordination(
        &mut self,
        hello: recovery::RoomCoordinationHello,
        admitted: &RoomCoordinationAuthority,
        expected: recovery::SessionProof,
        peer: &Signed<recovery::SessionProof>,
        turn: &StreamTurn,
    ) -> Result<recovery::CoordinationReply> {
        self.verify_room_coordination(&hello, admitted, expected, peer, turn)?;
        ensure!(admitted.local == recovery::Side::Other, "Ответ должен исходить от выбранного участника");
        let basis = self.recovery_room_basis(hello.proposal.data.room, now()?)?;
        basis.check(&hello.proposal.data)?;
        match hello.action {
            recovery::Coordination::Observe => {
                self.observe_room_policy(hello.proposal.clone(), shared_admin::random()?, turn)?;
                let approval = self.read_room_policy_vote(&hello.proposal)?;
                Ok(recovery::CoordinationReply::Observed { approval })
            }
            recovery::Coordination::Install { approvals } => {
                let proof = db::groups::RecoveryPolicyProof { policy: hello.proposal, receipts: approvals };
                self.install_room_coordination_policy(proof, turn)?;
                Ok(recovery::CoordinationReply::Installed { policy: admitted.selected.policy })
            }
            recovery::Coordination::IssueIntroduction { request, counterpart } => {
                let policy = self.repository.room_recovery_current_policy(basis.current.id())?
                    .context("Политика восстановления комнаты ещё не сохранена")?;
                ensure!(policy.policy == hello.proposal, "Политика восстановления комнаты изменилась");
                let value = self.make_room_introduction(
                    basis.current.id(), admitted.selected.policy, basis.current.head, basis.own,
                    counterpart, request, turn,
                )?;
                Ok(recovery::CoordinationReply::Introduction(value))
            }
            recovery::Coordination::DeliverIntroductions { pair } => {
                let current = self.repository.room_recovery_current_policy(basis.current.id())?
                    .context("Политика восстановления комнаты ещё не сохранена")?;
                ensure!(current.policy == hello.proposal, "Политика восстановления комнаты изменилась");
                let request = pair[0].data.request;
                let value = self.keep_room_introductions(&basis, pair, turn)?;
                ensure!(value == request);
                Ok(recovery::CoordinationReply::Delivered { request })
            }
            recovery::Coordination::ReadReady { request, counterpart } => {
                let current = self.repository.room_recovery_current_policy(basis.current.id())?
                    .context("Политика восстановления комнаты ещё не сохранена")?;
                ensure!(current.policy == hello.proposal);
                let proofs = self.ready_room_introduction(basis.current.id(), counterpart, request)?;
                Ok(recovery::CoordinationReply::Ready { proofs })
            }
        }
    }

    fn make_room_introduction(
        &mut self, room: Id, policy: Id, head: group::Head, own: Id, counterpart: Id,
        request: group::RequestId, turn: &StreamTurn,
    ) -> Result<Signed<recovery::Introduction>> {
        use kilogram_protocol::recovery_route_v1::Address;
        let wall = now()?;
        let Some((_, local)) = self.endpoint.as_ref() else { anyhow::bail!("Адрес устройства недоступен"); };
        let endpoint = *local.id.as_bytes();
        let address = if self.route.is_internet() {
            let relay = local.relay_urls().next().context("Адрес ретранслятора недоступен")?;
            Address::Relay(group::Limited::new(relay.as_str().as_bytes().to_vec())?)
        } else {
            Address::Ip(group::Limited::new(local.ip_addrs().filter(|addr| addr.ip().is_loopback()).take(2).copied().collect())?)
        };
        self.sign_room_introduction(recovery::Introduction {
            request, room, policy, head, member: own, counterpart, endpoint, address,
            issued: wall, expires: wall.checked_add(120).context("Срок адресного знакомства")?,
        }, turn)
    }

    fn keep_room_introductions(
        &mut self,
        basis: &RoomPolicyBasis,
        pair: [Signed<recovery::Introduction>; 2],
        turn: &StreamTurn,
    ) -> Result<group::RequestId> {
        let wall = now()?;
        let own = basis.own;
        ensure!(pair.iter().any(|entry| entry.data.member == own), "Адресное знакомство относится к другому месту");
        let peer = pair.iter().map(|entry| entry.data.member).find(|member| member != &own)
            .context("Участник комнаты недоступен")?;
        let retained = self.repository.room_recovery_current_policy(basis.current.id())?
            .context("Политика восстановления комнаты не подтверждена")?;
        let request = pair[0].data.request;
        let expires = pair[0].data.expires.min(pair[1].data.expires);
        let value = db::groups::RoomIntroductionPair { local: own, peer, revision: retained.policy.data.revision, pair };
        if self.repository.room_introduction_pairs(basis.current.id())?.contains(&value) {
            return Ok(request);
        }
        let operation = db::AccountOperation::SaveRoomIntroductionPair(Box::new(db::groups::SaveRoomIntroductionPair {
            expected_revision: basis.current.revision,
            wall,
            value,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall, expires, operation, turn)?;
        Ok(request)
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn schedule_room_policy_coordination(
        &mut self,
        wall: u64,
    ) -> Result<Vec<RoomCoordinationDial>> {
        if self.needs_reopen || !self.local_scope_authorized || !self.account_network_requested
            || self.stop.load(Ordering::Acquire) || self.route.lan().is_some()
            || self.route.effective()? == kilogram_transport_iroh::RoutePolicy::RelayOnly
        {
            return Ok(Vec::new());
        }
        let mut output = Vec::new();
        for record in self.repository.group_records()? {
            if record.phase != Phase::Active
                || !record.local.as_ref().is_some_and(|own| own.data.peer == record.creator())
            {
                continue;
            }
            let Some(progress) = self.repository.room_policy_progress(record.id())? else { continue; };
            if progress.proposal.data.head != record.head
                || self.active_room_preparation(record.id(), record.head, wall).is_none()
                || self.read_room_policy_vote(&progress.proposal)?.is_none()
            {
                continue;
            }
            let mut turns = Vec::new();
            let completed = progress.assembled()?;
            if let Some(policy) = &completed {
                let turn = StreamTurn::bounded();
                self.install_room_coordination_policy(policy.clone(), &turn.0)?;
            }
            for member in progress.proposal.data.members.iter() {
                let recipient = member.leaf;
                if recipient == progress.proposal.data.creator {
                    continue;
                }
                let action = if let Some(proof) = &completed {
                    if progress.installed.contains(&recipient) { continue; }
                    recovery::Coordination::Install { approvals: proof.receipts.clone() }
                } else {
                    if progress.received.iter().any(|entry| entry.data.leaf == recipient) { continue; }
                    recovery::Coordination::Observe
                };
                turns.push((recipient, action));
            }
            if turns.is_empty() && completed.is_some() {
                turns = self.room_introduction_request(&progress, wall)?;
            }
            for (recipient, action) in turns {
                let Ok((address, expires)) = self.room_policy_carrier(record.id(), record.head, recipient, wall) else {
                    // This member may simply be offline. Never substitute a
                    // friend's current Direct or a discovered public address.
                    continue;
                };
                let hello = recovery::RoomCoordinationHello {
                    proposal: progress.proposal.clone(), recipient, action,
                    challenge: crate::ordered_dialog::runtime2::recovery_readout::challenge()?,
                };
                output.push(RoomCoordinationDial { hello, address, expires });
            }
        }
        Ok(output)
    }

    pub(in crate::ordered_dialog::runtime2) fn accept_room_coordination_response(
        &mut self,
        hello: recovery::RoomCoordinationHello,
        admitted: &RoomCoordinationAuthority,
        expected: recovery::SessionProof,
        peer: &Signed<recovery::SessionProof>,
        response: recovery::CoordinationReply,
        turn: &StreamTurn,
    ) -> Result<()> {
        self.verify_room_coordination(&hello, admitted, expected, peer, turn)?;
        ensure!(admitted.local == recovery::Side::Holder, "Политика относится к другому создателю");
        if matches!(hello.action,
            recovery::Coordination::IssueIntroduction { .. }
                | recovery::Coordination::DeliverIntroductions { .. }
                | recovery::Coordination::ReadReady { .. })
        {
            return self.keep_room_introduction_response(&hello.proposal, hello.recipient, hello.action, response, turn);
        }
        match (hello.action, response) {
            (recovery::Coordination::Observe, recovery::CoordinationReply::Observed { approval }) => {
                let Some(vote) = approval else { return Ok(()); };
                if let Some(complete) = self.record_room_policy_vote(
                    &hello.proposal, hello.recipient, vote, shared_admin::random()?, turn,
                )? {
                    self.install_room_coordination_policy(complete, turn)?;
                }
            }
            (recovery::Coordination::Install { .. }, recovery::CoordinationReply::Installed { policy }) => {
                ensure!(policy == admitted.selected.policy, "Участник подтвердил другую политику");
                self.mark_room_policy_installed(&hello.proposal, hello.recipient, turn)?;
            }
            _ => anyhow::bail!("Ответ относится к другой операции подготовки комнаты"),
        }
        Ok(())
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn start_room_policy_preparation(
        &mut self,
        room: Id,
        head: group::Head,
        holder: Id,
        allow_cut: bool,
        action: Id,
    ) -> Result<Id> {
        let wall = now()?;
        let basis = self.recovery_room_basis(room, wall)?;
        ensure!(basis.current.head == head && basis.own == basis.creator
            && self.account_network_requested && self.route.lan().is_none()
            && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly,
            "Состав или сеть комнаты изменились");
        let retained = self.repository.room_policy_progress(room)?;
        let selected = if let Some(known) = &retained {
            let previous = &known.proposal.data;
            if previous.head == head {
                ensure!(previous.holder == holder && previous.allow_cut == allow_cut,
                    "Прежняя подготовка комнаты требует сверки");
                known.proposal.clone()
            } else {
                let revision = previous.revision.checked_add(1).context("Версия политики исчерпана")?;
                self.propose_room_recovery_policy(room, head, revision, holder, allow_cut)?
            }
        } else {
            let revision = self.repository.room_recovery_current_policy(room)?
                .map_or(Some(1), |known| known.policy.data.revision.checked_add(1))
                .context("Версия политики исчерпана")?;
            self.propose_room_recovery_policy(room, head, revision, holder, allow_cut)?
        };
        let turn = StreamTurn::bounded();
        self.observe_room_policy(selected.clone(), shared_admin::random()?, &turn.0)?;
        let shown = self.room_recovery_policy_display(&selected)?;
        self.approve_room_recovery_policy(shown, &selected, action)?;
        self.set_room_preparation_permit(room, head, wall, action)?;
        Ok(shown)
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_observed_room_policy(
        &mut self,
        room: Id,
        displayed: Id,
        action: Id,
    ) -> Result<()> {
        let progress = self.repository.room_policy_progress(room)?
            .context("Политика восстановления комнаты не была предложена")?;
        ensure!(self.active_room_preparation(room, progress.proposal.data.head, now()?).is_some(),
            "Разрешите подготовку этой комнаты");
        self.approve_room_recovery_policy(displayed, &progress.proposal, action)?;
        Ok(())
    }
}


impl Owner2 {
    fn room_introduction_request(
        &mut self,
        progress: &db::groups::RoomPolicyProgress,
        wall: u64,
    ) -> Result<Vec<(Id, recovery::Coordination)>> {
        let subject = &progress.proposal.data;
        let Some(pinned) = self.repository.room_recovery_current_policy(subject.room)? else {
            return Ok(Vec::new());
        };
        if pinned.policy != progress.proposal {
            return Ok(Vec::new());
        }
        let basis = self.recovery_room_basis(subject.room, wall)?;
        let policy = pinned.validate(&basis.current, basis.roster)?;
        let mut next = Vec::new();
        for member in subject.members.iter().filter(|row| row.leaf != subject.holder) {
            let peer = member.leaf;
            let mut plan = db::groups::RoomIntroductionPlan::from_policy(&policy, subject, peer)?;
            if let Some(stored) = self.repository.room_introduction_plan(subject.room, peer)? {
                if stored.policy == plan.policy && stored.revision == plan.revision {
                    plan = stored;
                }
            }
            if plan.prepared.is_some() {
                continue;
            }
            // Read back first once both addresses were delivered. The
            // introductions may since have expired but their exact request
            // may already have completed on both participants.
            if plan.delivered == [true, true] {
                next.push((subject.holder, recovery::Coordination::ReadReady { request: plan.request, counterpart: peer }));
            } else {
                next.push(Self::next_introduction(&plan, subject.creator, wall));
            }
        }
        Ok(next)
    }

    fn next_introduction(plan: &db::groups::RoomIntroductionPlan, creator: Id, wall: u64) -> (Id, recovery::Coordination) {
        if plan.pair[1] == creator && plan.announcements[1].as_ref().is_none_or(|row| wall >= row.data.expires) {
            return (plan.pair[0], recovery::Coordination::IssueIntroduction {
                request: plan.request, counterpart: creator,
            });
        }
        for (index, intro) in plan.announcements.iter().enumerate() {
            if intro.as_ref().is_none_or(|row| wall >= row.data.expires) {
                return (plan.pair[index], recovery::Coordination::IssueIntroduction {
                    request: plan.request,
                    counterpart: plan.pair[1 - index],
                });
            }
        }
        let pair = [plan.announcements[0].clone().expect("checked introduction"),
            plan.announcements[1].clone().expect("checked introduction")];
        let recipient = if plan.delivered[1] || plan.pair[1] == creator { plan.pair[0] } else { plan.pair[1] };
        (recipient, recovery::Coordination::DeliverIntroductions { pair })
    }

    fn keep_room_introduction_response(
        &mut self,
        proposal: &Signed<recovery::Policy>,
        recipient: Id,
        action: recovery::Coordination,
        response: recovery::CoordinationReply,
        turn: &StreamTurn,
    ) -> Result<()> {
        let wall = now()?;
        let subject = &proposal.data;
        let basis = self.recovery_room_basis(subject.room, wall)?;
        let pinned = self.repository.room_recovery_current_policy(subject.room)?
            .context("Политика восстановления комнаты не подтверждена")?;
        ensure!(pinned.policy == *proposal && basis.own == subject.creator);
        let policy = pinned.validate(&basis.current, basis.roster)?;
        let (request, other) = match &action {
            recovery::Coordination::IssueIntroduction { request, counterpart }
            | recovery::Coordination::ReadReady { request, counterpart } => (*request, *counterpart),
            recovery::Coordination::DeliverIntroductions { pair } => {
                let [holder, peer] = pair.each_ref().map(|value| &value.data);
                ensure!(holder.member == subject.holder);
                (holder.request, if recipient == holder.member { peer.member } else { holder.member })
            }
            _ => anyhow::bail!("Ответ не относится к подготовке маршрута"),
        };
        let peer = if recipient == subject.holder { other } else {
            ensure!(other == subject.holder);
            recipient
        };
        let mut plan = db::groups::RoomIntroductionPlan::from_policy(&policy, subject, peer)?;
        let mut expected_stamp = None;
        if let Some(stored) = self.repository.room_introduction_plan(subject.room, peer)? {
            if stored.policy == plan.policy && stored.revision == plan.revision {
                expected_stamp = Some(stored.stamp()?);
                plan = stored;
            }
        }
        ensure!(request == plan.request);
        if plan.prepared.is_some() { return Ok(()); }
        let index = usize::from(recipient != subject.holder);
        let expires = match (action, response) {
            (recovery::Coordination::IssueIntroduction { .. }, recovery::CoordinationReply::Introduction(row)) => {
                policy.check_introduction(recipient, other, request, &row, wall)?;
                let expires = row.data.expires;
                if plan.announcements[index].as_ref() != Some(&row) {
                    plan.announcements[index] = Some(row);
                    plan.delivered = [false; 2];
                }
                if plan.pair[1] == subject.creator && plan.announcements[1].as_ref().is_none_or(|row| wall >= row.data.expires) {
                    plan.announcements[1] = Some(self.make_room_introduction(
                        subject.room, plan.policy, plan.head, subject.creator, subject.holder, request, turn,
                    )?);
                    plan.delivered = [false; 2];
                }
                expires
            }
            (recovery::Coordination::DeliverIntroductions { pair }, recovery::CoordinationReply::Delivered { request: acknowledged }) => {
                ensure!(acknowledged == request && plan.announcements.each_ref().map(Option::as_ref) == [Some(&pair[0]), Some(&pair[1])]);
                plan.delivered[index] = true;
                if plan.pair[1] == subject.creator { plan.delivered[1] = true; }
                pair[0].data.expires.min(pair[1].data.expires)
            }
            (recovery::Coordination::ReadReady { .. }, recovery::CoordinationReply::Ready { proofs }) => {
                if let Some((pair, ready)) = proofs {
                    policy.verify_route_ready(pair.each_ref(), ready.each_ref())?;
                    plan.prepared = Some(db::groups::ReadyRoomDirections { pair, ready });
                } else if plan.announcements.iter().all(|row| row.as_ref().is_some_and(|row| wall < row.data.expires)) {
                    return Ok(());
                } else {
                    plan.delivered = [false; 2];
                }
                wall.checked_add(30).context("Срок проверки маршрута")?
            }
            _ => anyhow::bail!("Ответ относится к другой подготовке маршрута"),
        };
        let operation = db::AccountOperation::SaveRoomIntroductionPlan(Box::new(db::groups::SaveRoomIntroductionPlan {
            expected_revision: basis.current.revision, wall, expected_stamp, value: plan,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall, expires, operation, turn)
    }
}


pub(in crate::ordered_dialog::runtime2) struct RoomIntroductionDial {
    pub hello: recovery::EstablishRouteHello,
    pub address: iroh::EndpointAddr,
    pub expires: u64,
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn schedule_room_introductions(
        &mut self,
        wall: u64,
    ) -> Result<Vec<RoomIntroductionDial>> {
        if self.needs_reopen || !self.local_scope_authorized || !self.account_network_requested
            || self.stop.load(Ordering::Acquire) || self.route.lan().is_some()
            || self.route.effective()? == kilogram_transport_iroh::RoutePolicy::RelayOnly
        {
            return Ok(Vec::new());
        }
        let mut output = Vec::new();
        for record in self.repository.group_records()? {
            if record.phase != Phase::Active { continue; }
            let Some(policy) = self.repository.room_recovery_current_policy(record.id())? else { continue; };
            let subject = &policy.policy.data;
            if !record.local.as_ref().is_some_and(|own| own.data.id == subject.holder) { continue; }
            for entry in self.repository.room_introduction_pairs(record.id())? {
                if entry.local != subject.holder || entry.revision != subject.revision || wall >= entry.ends_at() {
                    continue;
                }
                if self.repository.room_recovery_live_route(record.id(), entry.peer)?.is_some_and(|route| {
                    route.pair[0].data.request == entry.pair[0].data.request && route.confirmed.iter().all(Option::is_some)
                }) { continue; }
                let expires = entry.ends_at();
                let hello = recovery::EstablishRouteHello {
                    introductions: entry.pair,
                    initiator: recovery::Side::Holder,
                    challenge: crate::ordered_dialog::runtime2::recovery_readout::challenge()?,
                };
                let turn = crate::ordered_dialog::runtime2::recovery_readout::StreamTurn::bounded();
                if let Ok(address) = self.room_introduction_target(&hello, &turn.0) {
                    output.push(RoomIntroductionDial { hello, address, expires });
                }
            }
        }
        Ok(output)
    }

    fn ready_room_introduction(
        &self,
        room: Id,
        counterpart: Id,
        request: group::RequestId,
    ) -> Result<Option<([Signed<recovery::RoomRoute>; 2], [Signed<recovery::ReadyRoute>; 2])>> {
        let Some(route) = self.repository.room_recovery_live_route(room, counterpart)? else {
            return Ok(None);
        };
        if route.pair[0].data.request != request { return Ok(None); }
        let [Some(first), Some(second)] = route.confirmed.clone() else { return Ok(None); };
        Ok(Some((route.pair.clone(), [first, second])))
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn room_preparation_views(
        &mut self,
    ) -> Result<Vec<crate::peer_app::RoomPreparationView>> {
        use crate::peer_app::{RoomHolderChoice, RoomPolicyView, RoomPreparationView};
        let wall = now()?;
        let settings = self.repository.recovery_settings()?;
        let mut results = Vec::new();
        for record in self.repository.group_records()? {
            if record.phase != Phase::Active { continue; }
            if !record.current_scoped()? {
                if let Some(legacy) = self.legacy_room_preparation_view(&record)? {
                    results.push(RoomPreparationView {
                        room: hex(&record.id()), title: record.title().to_owned(), head: record.head,
                        creator: record.local.as_ref().is_some_and(|own| own.data.peer == record.creator()),
                        holders: Vec::new(), channel: record.kind()? == Kind::Channel, policy: None, legacy: Some(legacy), listener: None,
                    });
                }
                continue;
            }
            let Ok(basis) = self.recovery_room_basis(record.id(), wall) else { continue; };
            let choices = basis.members.iter().enumerate()
                .filter(|(_, row)| row.leaf != basis.creator)
                .map(|(index, row)| RoomHolderChoice { leaf: hex(&row.leaf), position: index + 1 }).collect();
            let shown = self.repository.room_policy_progress(record.id())?
                .filter(|progress| progress.proposal.data.head == record.head);
            let policy = if let Some(shown) = shown {
                let subject = &shown.proposal.data;
                let index = basis.members.iter().position(|row| row.leaf == subject.holder)
                    .context("Назначенный хранитель недоступен")? + 1;
                let approved = self.read_room_policy_vote(&shown.proposal)?.is_some();
                let displayed = if approved { None } else { Some(hex(&self.room_recovery_policy_display(&shown.proposal)?)) };
                let pinned = self.repository.room_recovery_current_policy(record.id())?
                    .filter(|known| known.policy == shown.proposal);
                let (scope, ready) = if let Some(known) = pinned {
                    let scope = db::RecoveryScope::Room { room: record.id(), leaf: basis.own, revision: subject.revision };
                    let targets: Vec<_> = if basis.own == subject.holder {
                        subject.members.iter().filter(|row| row.leaf != basis.own).map(|row| row.leaf).collect()
                    } else { vec![subject.holder] };
                    let checked = known.validate(&record, basis.roster)?;
                    let mut ready = true;
                    for peer in targets {
                        let route = self.repository.room_recovery_live_route(record.id(), peer)?;
                        ready &= route.as_ref().is_some_and(|route| route.pair[0].data.policy == checked.digest()
                            && route.confirmed.iter().all(Option::is_some));
                    }
                    (ready.then_some(scope), ready)
                } else { (None, false) };
                Some(RoomPolicyView { displayed, holder_position: index, allow_cut: subject.allow_cut, approved,
                    ready, scope, allowed: scope.is_some_and(|value| settings.permitted(value)) })
            } else { None };
            results.push(RoomPreparationView {
                room: hex(&record.id()), title: record.title().to_owned(), head: record.head,
                creator: basis.creator == basis.own, holders: choices, channel: record.kind()? == Kind::Channel, policy, legacy: None,
                listener: self.active_room_preparation(record.id(), record.head, wall).map(|permit| hex(&permit.action)),
            });
        }
        Ok(results)
    }
}
