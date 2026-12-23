//! Initial creator recovery on the restored Owner. The active room table is
//! untouched until the exact holder receipt is read back.
use super::*;
use crate::ordered_dialog::runtime2::{
    groups_mls::WorkingMls,
    owner_scoped::LocalScopedDevice,
    recovery_readout::StreamTurn,
};
use kilogram_protocol::recovery_room_v1 as recovery;
use std::sync::atomic::Ordering;

#[path = "recovery_renewal.rs"]
mod renewal;

impl Owner2 {
    fn current_restored_room_preparation(
        &mut self,
        scope: db::RecoveryScope,
        expected_settings: u64,
        wall: u64,
    ) -> Result<(kilogram_state::RecoveryRoom, kilogram_state::PreparedRoom, kilogram_state::ScopedRecoveryDescriptor)> {
        let current = self.repository.recovery_settings()?;
        ensure!(current.generation == expected_settings && current.allows(scope)
            && self.account_network_requested && self.local_scope_authorized && !self.needs_reopen
            && !self.stop.load(Ordering::Acquire) && self.endpoint.is_some()
            && self.route.lan().is_none()
            && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
            && wall >= self.clock_high_water.load(Ordering::Acquire)
            && wall >= self.repository.account_profile()?.wall_high_water
            && !hooks::load()?.authority_read_failure,
            "Разрешение восстановления этой комнаты изменилось");
        self.repository.restored_creator_room(scope)?
            .context("Прежнее назначение создателя недоступно")
    }

    pub(in crate::ordered_dialog::runtime2) fn reserve_room_candidate_keys(
        &mut self,
        scope: db::RecoveryScope,
        settings_generation: u64,
        shown: Id,
        action: Id,
        turn: &StreamTurn,
    ) -> Result<()> {
        turn.check()?;
        let wall = now()?;
        let (room, prepared, descriptor) = self.current_restored_room_preparation(scope, settings_generation, wall)?;
        let signed = prepared.policy();
        let previous = &signed.data;
        let policy = recovery::Policy::verify(signed, prepared.receipts(), &previous.members, previous.creator, previous.roster)?;
        let display = group::digest(b"kg/room-recovery/start-creator/v1",
            &group::encode(&(scope, room.genesis_digest, policy.digest()), group::MAX_CONTROL)?);
        ensure!(display == shown, "Выбранная комната изменилась");
        if self.repository.room_candidate_keys(scope)?.is_some() { return Ok(()); }
        let old = policy.exact_member(previous.creator)?;
        let profile = self.repository.account_profile()?;
        let enrolled = kilogram_identity::DeviceCertificate::decode_and_verify(&profile.enrollment.certificate)?;
        let root_dir = self.recovery_root_dir.as_ref().context("Защищённое хранилище восстановления недоступно")?;
        let root = kilogram_identity::AccountRootState::load(root_dir)?;
        ensure!(root.account_id().as_bytes() == &profile.account
            && enrolled.device_id() == self.device.device_id(), "Профиль восстановления изменился");
        let credential = LocalScopedDevice::recover_from_descriptor(&root, &enrolled, &descriptor, old.floor, old.floor)?;
        let grant = credential.grant();
        let keys = credential.keys();
        let kind = if room.channel { Kind::Channel } else { Kind::Group };
        let workspace = WorkingMls::empty(room.room);
        let leaf = workspace.create_leaf_in(
            &keys.signing(), group::scoped::peer(grant)?, recovery::successor_leaf_id(grant)?, [0; 32], kind.leaf(true),
        )?;
        let package = group::Limited::new(workspace.key_package(&leaf)?)?;
        let leaf = recovery::SuccessorLeafProof::from_grant(leaf, grant)?;
        let (publication, direction) = super::recovery_routes::fresh_room_publication()?;
        let pending = db::groups::CandidateKeys::from_prepared_credential(
            room.room, shared_admin::random()?, leaf, package, keys, direction, publication, workspace.storage_snapshot()?,
        )?;
        let save = db::AccountOperation::SaveRoomCandidateKeys(Box::new(db::groups::SaveRoomCandidateKeys {
            scope, settings_generation, wall, pending,
        }));
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок подготовки комнаты")?, save, turn)
    }

    fn store_exact_room_candidate(
        &mut self,
        scope: db::RecoveryScope,
        expected_settings: u64,
        holder: recovery::Membership,
        direction: kilogram_protocol::recovery_route_v1::ReadKey,
        turn: &StreamTurn,
        action: Id,
    ) -> Result<recovery::CandidateOffer> {
        turn.check()?;
        let wall = now()?;
        let (room, prepared, _) = self.current_restored_room_preparation(scope, expected_settings, wall)?;
        let signed = prepared.policy();
        let previous = &signed.data;
        let policy = recovery::Policy::verify(signed, prepared.receipts(), &previous.members, previous.creator, previous.roster)?;
        ensure!(holder == policy.exact_member(previous.holder)?, "Хранитель комнаты изменился");
        let keys = self.repository.room_candidate_keys(scope)?.context("Смена создателя ещё не подготовлена")?;
        ensure!(!keys.proposed_direction().shares_material(&direction), "Направления восстановления совпадают");
        let grant = kilogram_identity::ScopedGrant::decode(keys.leaf.grant())?;
        let next = recovery::Membership { leaf: keys.leaf.leaf().data.id, device: keys.leaf.leaf().data.peer.device, floor: grant.floor() };
        let proposed = recovery::Intent {
            request: keys.request,
            room: room.room,
            genesis: room.genesis_digest,
            parent: room.head,
            roster: previous.roster,
            policy: policy.digest(),
            old_leaf: previous.creator,
            new_leaf: next,
            key_package: group::digest(b"kg/room-recovery/key-package/v1", &keys.package),
            next_routes: [direction.commitment()?, keys.proposed_direction().commitment()?],
        }.sign(&keys.scoped_keys().signing())?;
        if let Some(known) = self.repository.room_candidate_proposal(scope)? {
            ensure!(known.selected.intent == proposed && known.selected.holder_direction == direction,
                "Прежняя смена создателя требует сверки");
            return Ok(recovery::CandidateOffer { intent: proposed, package: keys.package.clone(), direction: keys.proposed_direction().clone() });
        }
        let value = db::groups::CandidateIntent { created: wall, intent: proposed.clone(), holder_direction: direction };
        let save = db::AccountOperation::SaveRoomCandidateIntent(Box::new(db::groups::SaveCandidateIntent {
            scope, settings_generation: expected_settings, wall, value,
        }));
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок подготовки комнаты")?, save, turn)?;
        Ok(recovery::CandidateOffer { intent: proposed, package: keys.package.clone(), direction: keys.proposed_direction().clone() })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::ordered_dialog::runtime2) struct CandidateAuthority {
    pub scope: db::RecoveryScope,
    pub settings_generation: u64,
    pub selected: recovery::SessionBinding,
    pub members: [recovery::Membership; 2],
    pub side: recovery::Side,
    pub endpoints: [Id; 2],
}

#[derive(Clone)]
pub(in crate::ordered_dialog::runtime2) struct VerifiedCandidateTurn {
    hello: recovery::CandidateHello,
    authority: CandidateAuthority,
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn room_candidate_hello(
        &mut self,
        scope: db::RecoveryScope,
        settings_generation: u64,
    ) -> Result<recovery::CandidateHello> {
        let (_, prepared, _) = self.current_restored_room_preparation(scope, settings_generation, now()?)?;
        let signed = prepared.policy();
        let old = &signed.data;
        let policy = recovery::Policy::verify(signed, prepared.receipts(), &old.members, old.creator, old.roster)?;
        let keys = self.repository.room_candidate_keys(scope)?.context("Смена создателя ещё не подготовлена")?;
        Ok(recovery::CandidateHello {
            request: keys.request,
            room: old.room,
            policy: policy.digest(),
            parent: old.head,
            holder: old.holder,
            candidate: keys.leaf.clone(),
            package: group::digest(b"kg/room-recovery/key-package/v1", &keys.package),
            challenge: crate::ordered_dialog::runtime2::recovery_readout::challenge()?,
        })
    }

    pub(in crate::ordered_dialog::runtime2) fn admit_room_candidate(
        &mut self,
        hello: &recovery::CandidateHello,
        side: recovery::Side,
        expected_scope: Option<db::RecoveryScope>,
        local_endpoint: Id,
        remote_endpoint: Id,
        turn: &StreamTurn,
    ) -> Result<CandidateAuthority> {
        turn.check()?;
        let wall = now()?;
        let settings_generation = self.repository.recovery_settings()?.generation;
        ensure!(self.endpoint.as_ref().is_some_and(|(_, addr)| addr.id.as_bytes() == &local_endpoint),
            "Устройство сменило адрес во время подготовки комнаты");
        let (scope, policy) = match side {
            recovery::Side::Holder => {
                let pinned = self.repository.room_recovery_current_policy(hello.room)?
                    .context("Прежнее назначение хранителя недоступно")?;
                let old = &pinned.policy.data;
                let scope = db::RecoveryScope::Room { room: hello.room, leaf: hello.holder, revision: old.revision };
                ensure!(expected_scope.is_none_or(|value| value == scope));
                let admission = super::recovery_holder::RoomHolderApproval {
                    scope,
                    settings_generation,
                    endpoint: local_endpoint,
                    displayed: hello.policy,
                    expires: wall.checked_add(30).context("Срок проверки хранителя")?,
                };
                self.current_holder(&admission, turn)?;
                (scope, recovery::Policy::verify(&pinned.policy, &pinned.receipts, &old.members, old.creator, old.roster)?)
            }
            recovery::Side::Other => {
                let scope = expected_scope.context("Комната восстановления не выбрана")?;
                let (_, saved, _) = self.current_restored_room_preparation(scope, settings_generation, wall)?;
                let proof = saved.policy();
                let old = &proof.data;
                let keys = self.repository.room_candidate_keys(scope)?.context("Смена создателя ещё не подготовлена")?;
                ensure!(hello.request == keys.request && hello.candidate == keys.leaf
                    && hello.package == group::digest(b"kg/room-recovery/key-package/v1", &keys.package),
                    "Подготовленная смена создателя изменилась");
                (scope, recovery::Policy::verify(proof, saved.receipts(), &old.members, old.creator, old.roster)?)
            }
        };
        let (selected, candidate) = policy.check_candidate_hello(hello)?;
        let mut endpoints = [remote_endpoint; 2];
        endpoints[side.index()] = local_endpoint;
        Ok(CandidateAuthority {
            scope, settings_generation, selected, members: [policy.exact_member(hello.holder)?, candidate], side, endpoints,
        })
    }

    fn current_room_candidate(
        &mut self,
        hello: &recovery::CandidateHello,
        known: &CandidateAuthority,
        turn: &StreamTurn,
    ) -> Result<()> {
        let current = self.admit_room_candidate(hello, known.side, Some(known.scope),
            known.endpoints[known.side.index()], known.endpoints[1 - known.side.index()], turn)?;
        ensure!(&current == known, "Роль восстановления комнаты изменилась");
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_room_candidate_session(
        &mut self,
        hello: &recovery::CandidateHello,
        known: &CandidateAuthority,
        claim: recovery::SessionProof,
        turn: &StreamTurn,
    ) -> Result<Signed<recovery::SessionProof>> {
        self.current_room_candidate(hello, known, turn)?;
        ensure!(claim.side == known.side && claim.selected == known.selected && claim.endpoints == known.endpoints);
        let signing = match known.side {
            recovery::Side::Holder => self.group_signer(hello.room)?,
            recovery::Side::Other => self.repository.room_candidate_keys(known.scope)?
                .context("Удостоверение смены создателя недоступно")?.scoped_keys().signing(),
        };
        Ok(claim.sign(&signing, known.members[claim.side.index()])?)
    }

    pub(in crate::ordered_dialog::runtime2) fn verify_room_candidate_session(
        &mut self,
        hello: &recovery::CandidateHello,
        known: &CandidateAuthority,
        claim: recovery::SessionProof,
        proof: &Signed<recovery::SessionProof>,
        turn: &StreamTurn,
    ) -> Result<VerifiedCandidateTurn> {
        self.current_room_candidate(hello, known, turn)?;
        ensure!(claim.side != known.side && claim.selected == known.selected && claim.endpoints == known.endpoints);
        claim.verify(proof, known.members[claim.side.index()])?;
        Ok(VerifiedCandidateTurn { hello: hello.clone(), authority: known.clone() })
    }

    pub(in crate::ordered_dialog::runtime2) fn share_room_holder_direction(
        &mut self,
        verified: &VerifiedCandidateTurn,
        turn: &StreamTurn,
    ) -> Result<kilogram_protocol::recovery_route_v1::ReadKey> {
        let hello = &verified.hello;
        let known = &verified.authority;
        self.current_room_candidate(hello, known, turn)?;
        ensure!(known.side == recovery::Side::Holder);
        if let Some(value) = self.repository.selected_holder_direction(known.selected)? {
            return Ok(value.key.clone());
        }
        let wall = now()?;
        let room = self.repository.group_record(hello.room)?.context("Комната недоступна")?;
        let (publisher, key) = super::recovery_routes::fresh_room_publication()?;
        let next = db::groups::SelectedHolderDirection::from_candidate(known.selected, key.clone(), publisher)?;
        let save = db::groups::SaveHolderDirection {
            expected_revision: room.revision, scope: known.scope,
            settings_generation: known.settings_generation, wall, hello: hello.clone(), next,
        };
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?,
            db::AccountOperation::SaveRoomHolderDirection(Box::new(save)), turn)?;
        Ok(key)
    }

    pub(in crate::ordered_dialog::runtime2) fn prepare_room_candidate_offer(
        &mut self,
        verified: &VerifiedCandidateTurn,
        holder: kilogram_protocol::recovery_route_v1::ReadKey,
        turn: &StreamTurn,
    ) -> Result<recovery::CandidateOffer> {
        let known = &verified.authority;
        self.current_room_candidate(&verified.hello, known, turn)?;
        ensure!(known.side == recovery::Side::Other);
        self.store_exact_room_candidate(known.scope, known.settings_generation, known.members[0],
            holder, turn, shared_admin::random()?)
    }

    pub(in crate::ordered_dialog::runtime2) fn observe_room_candidate_offer(
        &mut self,
        verified: &VerifiedCandidateTurn,
        offer: recovery::CandidateOffer,
        turn: &StreamTurn,
    ) -> Result<()> {
        let hello = &verified.hello;
        let known = &verified.authority;
        self.current_room_candidate(hello, known, turn)?;
        ensure!(known.side == recovery::Side::Holder);
        let wall = now()?;
        let selected = known.selected;
        let value = db::groups::ObservedCreatorOffer { selected, candidate: hello.candidate.clone(), offer };
        if self.repository.observed_room_creator_offer(hello.room)?.as_ref() == Some(&value) {
            return Ok(());
        }
        let room = self.repository.group_record(hello.room)?.context("Комната недоступна")?;
        let save = db::groups::SaveObservedCreatorOffer {
            expected_revision: room.revision, scope: known.scope,
            settings_generation: known.settings_generation, wall, value,
        };
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?,
            db::AccountOperation::SaveRoomCreatorOffer(Box::new(save)), turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn room_candidate_send_permit(
        &mut self,
        verified: &VerifiedCandidateTurn,
        turn: &StreamTurn,
    ) -> Result<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        self.current_room_candidate(&verified.hello, &verified.authority, turn)?;
        Ok(self.recovery_proposal_permits.entry(verified.authority.scope)
            .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))).clone())
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn may_start_room_recovery(&self, scope: db::RecoveryScope, peer: Id, wall: u64) -> Result<bool> {
        if wall < self.clock_high_water.load(Ordering::Acquire) { return Ok(false); }
        let Some((_, prepared, _)) = self.repository.restored_creator_room(scope)? else { return Ok(false); };
        Ok(prepared.policy().data.holder == peer && self.repository.room_candidate_keys(scope)?.is_some())
    }
}

impl Owner2 {
    fn checked_candidate_welcome(
        &mut self,
        scope: db::RecoveryScope,
        generation: u64,
        envelope: &recovery::CreatorStageEnvelope,
        wall: u64,
    ) -> Result<(db::groups::CandidateProposal, db::groups::RecoveryPolicyProof, recovery::CheckedIntent, WorkingMls)> {
        let (_, prepared, _) = self.current_restored_room_preparation(scope, generation, wall)?;
        let proposal = self.repository.room_candidate_proposal(scope)?
            .context("Прежнее намерение смены недоступно")?;
        let anchor = prepared.policy();
        let old = &anchor.data;
        let policy = recovery::Policy::verify(anchor, prepared.receipts(), &old.members, old.creator, old.roster)?;
        let package = group::digest(b"kg/room-recovery/key-package/v1", &proposal.keys.package);
        let exact = envelope.checked(&policy, &proposal.selected.intent, &proposal.keys.leaf, package)?;
        let issuer = envelope.material.before.iter().find(|row| row.data.id == old.holder)
            .context("Хранитель комнаты изменился")?;
        let isolated = WorkingMls::restore(old.room, &proposal.keys.provider())?;
        // The only copy consumed here is detached from the active room. On
        // reopen the protected original KeyPackage can verify the same frame.
        isolated.welcome(&envelope.welcome, issuer.data.peer, proposal.keys.leaf.leaf(),
            envelope.holder_stage.data.head, &envelope.material.after)?;
        Ok((proposal, db::groups::RecoveryPolicyProof { policy: anchor.clone(),
            receipts: group::Limited::new(prepared.receipts().to_vec())? }, exact, isolated))
    }

    pub(in crate::ordered_dialog::runtime2) fn observe_room_candidate_stage(
        &mut self,
        verified: &VerifiedCandidateTurn,
        envelope: recovery::CreatorStageEnvelope,
        turn: &StreamTurn,
    ) -> Result<()> {
        let known = &verified.authority;
        self.current_room_candidate(&verified.hello, known, turn)?;
        ensure!(known.side == recovery::Side::Other);
        if self.repository.observed_room_candidate_stage(known.selected.room)?.as_ref() == Some(&envelope) { return Ok(()); }
        let wall = now()?;
        self.checked_candidate_welcome(known.scope, known.settings_generation, &envelope, wall)?;
        let work = db::AccountOperation::SaveRoomObservedStage(Box::new(db::groups::SaveObservedCandidateStage {
            scope: known.scope, settings_generation: known.settings_generation, wall, envelope,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?, work, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_observed_room_candidate_stage(
        &mut self,
        scope: db::RecoveryScope,
        settings_generation: u64,
        displayed: Id,
        action: Id,
    ) -> Result<()> {
        let db::RecoveryScope::Room { room, .. } = scope else { anyhow::bail!("Выбрана другая комната"); };
        let envelope = self.repository.observed_room_candidate_stage(room)?
            .context("Показанная смена создателя недоступна")?;
        ensure!(envelope.display()? == displayed, "Показанная смена создателя изменилась");
        let wall = now()?;
        let (proposal, _, checked, _) = self.checked_candidate_welcome(scope, settings_generation, &envelope, wall)?;
        let confirmed = checked.sign_stage(&proposal.keys.scoped_keys().signing(), envelope.holder_stage.data.clone(), false)?;
        let work = db::AccountOperation::SaveRoomCandidateConfirmation(Box::new(db::groups::SaveCandidateConfirmation {
            scope, settings_generation, wall, approved: displayed,
            value: db::groups::CandidateConfirmation { material: envelope.material, holder_stage: envelope.holder_stage, confirmed },
        }));
        let turn = StreamTurn::bounded();
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок проверки комнаты")?, work, &turn.0)
    }

    pub(in crate::ordered_dialog::runtime2) fn activate_room_creator_after_readback(
        &mut self,
        scope: db::RecoveryScope,
        settings_generation: u64,
        certificate: recovery::ConfirmedCreatorLeaf,
        turn: &StreamTurn,
    ) -> Result<()> {
        turn.check()?;
        let db::RecoveryScope::Room { room, .. } = scope else { anyhow::bail!("Выбрана другая комната"); };
        if let Some(known) = self.repository.room_candidate_committed(room)? {
            ensure!(known == certificate, "Комната уже приняла другое решение");
            return Ok(());
        }
        let envelope = self.repository.observed_room_candidate_stage(room)?
            .context("Подготовленная смена создателя недоступна")?;
        let local = self.repository.room_candidate_confirmation(room)?
            .context("Подтверждение создателя не сохранено")?;
        let wall = now()?;
        let (proposal, old_policy, checked, mls) = self.checked_candidate_welcome(scope, settings_generation, &envelope, wall)?;
        ensure!(certificate.intent == proposal.selected.intent && certificate.proof == proposal.keys.leaf
            && certificate.holder_stage == envelope.holder_stage && certificate.candidate_stage == local.confirmed,
            "Хранитель подтвердил другое решение");
        checked.check_stage(&certificate.holder_stage, &certificate.candidate_stage)?;
        let digest = checked.check_decision(&certificate.holder_stage.data, &certificate.decision)?;
        let material = envelope.material;
        let mut record = restored_room_record(material.origin.clone().into(), certificate.holder_stage.data.head,
            material.after.clone(), Some(proposal.keys.leaf.leaf().clone()));
        let prior = restored_room_record(material.origin.clone().into(), proposal.selected.intent.data.parent, material.before, None);
        record.record_creator_replacement(&prior, proposal.keys.leaf.leaf().data.peer, digest)?;
        let opening = old_policy.policy.data.opening.clone();
        let proof = super::super::scoped_rooms::ConfirmedMember::from_durable(old_policy, certificate.clone(), &record)?;
        let keys = proposal.keys.scoped_keys();
        let identity = super::super::scoped_rooms::RoomIdentity::recovered_creator(&record, proof,
            super::super::scoped_rooms::LocalKeys::new(&keys.signing(), &keys.authority_nonce()?), &opening)?;
        let channel = if record.kind()? == Kind::Channel {
            let state = db::groups::ChannelState {
                membership: digest, cursors: Default::default(), intents: Default::default(), skipped: 0,
            };
            Some(Box::new(db::groups::ChannelApply { state: Some(state),
                epochs: group::Limited::new(vec![db::groups::ChannelEpoch::new(record.head)])?, ..Default::default() }))
        } else { None };
        let mut change = Change::new(record);
        change.apply.secrets = SecretChange::Replace(super::super::scoped_rooms::combine(&identity, &mls.snapshot()?)?.to_vec());
        let operation = db::AccountOperation::ActivateRoomCreator(Box::new(db::groups::ActivateCreatorCandidate {
            scope, settings_generation, wall, certificate, group: Box::new(change.apply), channel,
        }));
        self.revoke_room_recovery_dispatches(room);
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?, operation, turn)
    }
}

fn restored_room_record(
    origin: db::groups::RoomOrigin,
    head: Head,
    roster: group::Roster,
    local: Option<Signed<group::Leaf>>,
) -> Record {
    Record { origin, creator_history: Default::default(), revision: 1, head, roster, local,
        phase: Phase::Active, pending: None, frontier: Default::default(), events: Default::default(),
        gaps: Default::default(), debts: Default::default(), seen: Default::default(), transitions: Default::default(),
        closure: None, conflict: None, unconfirmed: 0 }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn room_holder_stage_for_candidate(
        &mut self,
        verified: &VerifiedCandidateTurn,
        turn: &StreamTurn,
    ) -> Result<Option<recovery::CreatorStageEnvelope>> {
        let known = &verified.authority;
        self.current_room_candidate(&verified.hello, known, turn)?;
        ensure!(known.side == recovery::Side::Holder);
        let Some(stage) = self.repository.room_recovery_holder_stage(known.selected.room, known.selected.request)? else { return Ok(None); };
        if now()? >= stage.expires { return Ok(None); }
        ensure!(stage.successor == verified.hello.candidate
            && stage.intent.data.key_package == verified.hello.package && stage.intent.data.policy == known.selected.policy);
        Ok(Some(stage.envelope()))
    }

    pub(in crate::ordered_dialog::runtime2) fn staged_room_candidate_confirmation(
        &mut self,
        verified: &VerifiedCandidateTurn,
        envelope: recovery::CreatorStageEnvelope,
        turn: &StreamTurn,
    ) -> Result<Option<Signed<recovery::Stage>>> {
        self.observe_room_candidate_stage(verified, envelope.clone(), turn)?;
        let known = &verified.authority;
        let Some(local) = self.repository.room_candidate_confirmation(known.selected.room)? else { return Ok(None); };
        ensure!(local.material == envelope.material && local.holder_stage == envelope.holder_stage);
        Ok(Some(local.confirmed))
    }

    pub(in crate::ordered_dialog::runtime2) fn record_room_holder_confirmation(
        &mut self,
        verified: &VerifiedCandidateTurn,
        confirmed: Signed<recovery::Stage>,
        turn: &StreamTurn,
    ) -> Result<()> {
        let known = &verified.authority;
        self.current_room_candidate(&verified.hello, known, turn)?;
        ensure!(known.side == recovery::Side::Holder);
        let stage = self.repository.room_recovery_holder_stage(known.selected.room, known.selected.request)?
            .context("Подготовленная смена создателя недоступна")?;
        let wall = now()?;
        let value = db::groups::ReadyHolderCommit {
            scope: known.scope, settings_generation: known.settings_generation,
            request: known.selected.request, displayed: stage.stage.data.intent, candidate: confirmed, renewed: None,
        };
        if self.repository.ready_room_holder_commit(known.selected.room)?.is_some_and(|saved| {
            saved.scope == value.scope && saved.settings_generation == value.settings_generation
                && saved.request == value.request && saved.displayed == value.displayed && saved.candidate == value.candidate
        }) { return Ok(()); }
        self.commit_room_recovery_work(shared_admin::random()?, wall, stage.expires,
            db::AccountOperation::SaveRoomHolderConfirmation(Box::new(db::groups::SaveHolderConfirmation { wall, value })), turn)
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn room_creator_read_hello(
        &mut self,
        scope: db::RecoveryScope,
        settings_generation: u64,
    ) -> Result<recovery::CreatorReadHello> {
        let candidate = self.room_candidate_hello(scope, settings_generation)?;
        let (room, prepared, _) = self.current_restored_room_preparation(scope, settings_generation, now()?)?;
        let current = self.repository.room_candidate_proposal(scope)?.context("Намерение восстановления недоступно")?;
        let signed = prepared.policy();
        let body = &signed.data;
        let policy = recovery::Policy::verify(signed, prepared.receipts(), &body.members, body.creator, body.roster)?;
        Ok(recovery::CreatorReadHello { candidate, intent: current.checked(&policy, &room)?.digest() })
    }

    pub(in crate::ordered_dialog::runtime2) fn admit_room_creator_read(
        &mut self,
        hello: &recovery::CreatorReadHello,
        side: recovery::Side,
        scope: Option<db::RecoveryScope>,
        renewal: bool,
        endpoint: Id,
        remote: Id,
        turn: &StreamTurn,
    ) -> Result<CandidateAuthority> {
        turn.check()?;
        let stamp = self.repository.recovery_settings()?;
        let wall = now()?;
        let room = hello.candidate.room;
        ensure!(self.account_network_requested && self.local_scope_authorized && !self.needs_reopen
            && !self.stop.load(Ordering::Acquire) && self.route.lan().is_none()
            && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
            && self.endpoint.as_ref().is_some_and(|(_, addr)| addr.id.as_bytes() == &endpoint)
            && wall >= self.clock_high_water.load(Ordering::Acquire) && wall >= self.repository.account_profile()?.wall_high_water
            && !hooks::load()?.authority_read_failure, "Разрешение сверки комнаты изменилось");
        let (scope, policy) = if side == recovery::Side::Other {
            let scope = scope.context("Комната восстановления не выбрана")?;
            let (room, prepared, _) = self.current_restored_room_preparation(scope, stamp.generation, wall)?;
            let value = self.repository.room_candidate_proposal(scope)?.context("Намерение восстановления недоступно")?;
            let proof = prepared.policy();
            let old = &proof.data;
            let policy = recovery::Policy::verify(proof, prepared.receipts(), &old.members, old.creator, old.roster)?;
            ensure!(value.checked(&policy, &room)?.digest() == hello.intent
                && value.keys.request == hello.candidate.request && value.keys.leaf == hello.candidate.candidate
                && group::digest(b"kg/room-recovery/key-package/v1", &value.keys.package) == hello.candidate.package,
                "Намерение восстановления изменилось");
            (scope, policy)
        } else {
            let pinned = self.repository.room_recovery_pinned_policy(room)?.context("Прежняя политика комнаты недоступна")?;
            let old = &pinned.policy.data;
            let actual_scope = db::RecoveryScope::Room { room, leaf: old.holder, revision: old.revision };
            ensure!(scope.is_none_or(|value| value == actual_scope) && stamp.allows(actual_scope));
            let current = self.repository.group_record(room)?.context("Комната недоступна")?;
            let policy = recovery::Policy::verify(&pinned.policy, &pinned.receipts, &old.members, old.creator, old.roster)?;
            let holder = policy.exact_member(old.holder)?;
            ensure!(current.phase == Phase::Active && current.local.as_ref().is_some_and(|own| {
                own.data.id == holder.leaf && current.roster.contains(own)
                    && own.data.peer.device == holder.device && own.data.peer.certificate == holder.floor.digest
                    && &own.data.peer.account == holder.floor.authority.as_bytes()
            }), "Участие хранителя больше не подтверждено");
            if let Some(result) = self.repository.room_recovery_commit_record(room, hello.candidate.request)? {
                let certificate = result.certificate();
                let change = current.creator_history.transition_to(certificate.decision.data.stage.head)
                    .context("Решение больше не относится к этой комнате")?;
                ensure!(current.creator() == change.after && result.successor == hello.candidate.candidate
                    && result.intent.data.key_package == hello.candidate.package && certificate.holder_stage.data.intent == hello.intent,
                    "Сохранённое решение относится к другой смене");
                certificate.check(&policy, change.parent, old.roster, change.child, change.decision)?;
            } else {
                let value = self.repository.room_recovery_holder_stage(room, hello.candidate.request)?
                    .context("Смена создателя ещё не подготовлена")?;
                let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&current.roster, group::MAX_CONTROL)?);
                pinned.validate(&current, roster)?;
                ensure!(value.stage.data.intent == hello.intent && value.successor == hello.candidate.candidate
                    && value.intent.data.key_package == hello.candidate.package);
            }
            (actual_scope, policy)
        };
        let (selected, candidate) = policy.check_creator_readback(hello, renewal)?;
        let mut endpoints = [remote; 2];
        endpoints[side.index()] = endpoint;
        Ok(CandidateAuthority { scope, settings_generation: stamp.generation, selected,
            members: [policy.exact_member(hello.candidate.holder)?, candidate], side, endpoints })
    }

    fn current_room_creator_read(
        &mut self,
        hello: &recovery::CreatorReadHello,
        known: &CandidateAuthority,
        turn: &StreamTurn,
    ) -> Result<()> {
        let renewal = known.selected.purpose == recovery::Purpose::ConfirmCreatorRenewal;
        let current = self.admit_room_creator_read(hello, known.side, Some(known.scope), renewal,
            known.endpoints[known.side.index()], known.endpoints[1 - known.side.index()], turn)?;
        ensure!(&current == known, "Граница сверки смены изменилась");
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_room_creator_read(
        &mut self,
        hello: &recovery::CreatorReadHello,
        known: &CandidateAuthority,
        claim: recovery::SessionProof,
        turn: &StreamTurn,
    ) -> Result<Signed<recovery::SessionProof>> {
        self.current_room_creator_read(hello, known, turn)?;
        ensure!(claim.side == known.side && claim.selected == known.selected && claim.endpoints == known.endpoints);
        let signing = if known.side == recovery::Side::Holder { self.group_signer(known.selected.room)? } else {
            self.repository.room_candidate_keys(known.scope)?.context("Удостоверение смены недоступно")?.scoped_keys().signing()
        };
        Ok(claim.sign(&signing, known.members[claim.side.index()])?)
    }

    pub(in crate::ordered_dialog::runtime2) fn verify_room_creator_read(
        &mut self,
        hello: &recovery::CreatorReadHello,
        known: &CandidateAuthority,
        claim: recovery::SessionProof,
        proof: &Signed<recovery::SessionProof>,
        turn: &StreamTurn,
    ) -> Result<()> {
        self.current_room_creator_read(hello, known, turn)?;
        ensure!(claim.side != known.side && claim.selected == known.selected && claim.endpoints == known.endpoints);
        Ok(claim.verify(proof, known.members[claim.side.index()])?)
    }

    pub(in crate::ordered_dialog::runtime2) fn room_creator_read_result(
        &mut self,
        hello: &recovery::CreatorReadHello,
        known: &CandidateAuthority,
        claim: recovery::SessionProof,
        proof: &Signed<recovery::SessionProof>,
        turn: &StreamTurn,
    ) -> Result<(recovery::CreatorReadback, std::sync::Arc<std::sync::atomic::AtomicBool>)> {
        self.verify_room_creator_read(hello, known, claim, proof, turn)?;
        ensure!(known.side == recovery::Side::Holder);
        let room = known.selected.room;
        let request = known.selected.request;
        let result = if let Some(saved) = self.repository.room_recovery_commit_record(room, request)? {
            recovery::CreatorReadback::Committed(Box::new(saved.certificate()))
        } else {
            let value = self.repository.room_recovery_holder_stage(room, request)?.context("Ожидаемая смена недоступна")?;
            let displayed = value.envelope().display()?;
            let wall = now()?;
            if let Some(holder) = self.repository.room_holder_choice(room)?.filter(|choice|
                choice.data.request == request && (choice.data.issued..choice.data.expires).contains(&wall))
            {
                recovery::CreatorReadback::RenewalOffer { envelope: Box::new(value.envelope()), holder }
            } else if self.repository.ready_room_holder_commit(room)?.is_some() {
                recovery::CreatorReadback::Confirmed { request, displayed }
            } else { recovery::CreatorReadback::Staged { request, displayed } }
        };
        let permit = self.recovery_proposal_permits.entry(known.scope)
            .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))).clone();
        Ok((result, permit))
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn room_replacement_views(
        &mut self,
    ) -> Result<Vec<crate::peer_app::RoomReplacementView>> {
        use crate::peer_app::{RoomReplacementChoice, RoomReplacementView};
        let settings = self.repository.recovery_settings()?;
        let wall = now()?;
        let mut output = Vec::new();
        if let Some(metadata) = self.repository.recovered_metadata()? && let Some(known) = metadata.catalogue() {
            for room in known.rooms() {
                let Some(leaf) = room.leaf else { continue; };
                let Some(policy) = known.prepared_rooms().iter().find(|row| row.room() == room.room) else { continue; };
                let scope = db::RecoveryScope::Room { room: room.room, leaf, revision: policy.policy().data.revision };
                if self.repository.room_candidate_committed(room.room)?.is_some() {
                    output.push(RoomReplacementView { scope, title: room.title.clone(),
                        allowed: settings.permitted(scope), show_permission: false, choice: None, changed: true });
                    continue;
                }
                if self.repository.restored_creator_room(scope)?.is_none() {
                    if self.repository.restored_room_member(scope)?.is_some() {
                        let choice = if let Some(pending) = self.repository.room_lost_member_observed_welcome(scope)? {
                            let known = self.repository.room_lost_member_confirmation(scope)?;
                            if settings.allows(scope)
                                && (pending.stage.issuer_stage.data.confirmed_at..pending.stage.issuer_stage.data.expires).contains(&wall)
                                && known.is_none_or(|approved| approved.stage != pending.stage)
                            {
                                Some(RoomReplacementChoice::ConfirmReturnedMember { displayed: hex(&pending.display()?) })
                            } else { None }
                        } else {
                            self.lost_member_start_choice(scope, settings.generation, wall)?
                        };
                        output.push(RoomReplacementView { scope, title: room.title.clone(),
                            allowed: settings.permitted(scope), show_permission: true, choice, changed: false });
                    }
                    continue;
                }
                let choice = if settings.allows(scope) && self.account_network_requested && self.endpoint.is_some() {
                    if let Some(renewal) = self.repository.room_candidate_renewal(room.room)? {
                        if renewal.own.is_none() && (renewal.holder.data.issued..renewal.holder.data.expires).contains(&wall) {
                            Some(RoomReplacementChoice::RenewCreator { displayed: hex(&renewal.display()?) })
                        } else { None }
                    } else if let Some(staged) = self.repository.observed_room_candidate_stage(room.room)? {
                        if self.repository.room_candidate_confirmation(room.room)?.is_none() {
                            Some(RoomReplacementChoice::ApproveCreator { displayed: hex(&staged.display()?) })
                        } else { None }
                    } else if self.repository.room_candidate_keys(scope)?.is_none() {
                        let anchor = policy.policy();
                        let body = &anchor.data;
                        let policy = recovery::Policy::verify(anchor, policy.receipts(), &body.members, body.creator, body.roster)?;
                        let displayed = group::digest(b"kg/room-recovery/start-creator/v1",
                            &group::encode(&(scope, room.genesis_digest, policy.digest()), group::MAX_CONTROL)?);
                        Some(RoomReplacementChoice::ReserveCreator { displayed: hex(&displayed) })
                    } else { None }
                } else { None };
                output.push(RoomReplacementView { scope, title: room.title.clone(),
                    allowed: settings.permitted(scope), show_permission: true, choice, changed: false });
            }
        }
        for room in self.repository.group_records()? {
            if let Some(view) = self.lost_member_issuer_view(&room, wall)? {
                output.push(view);
                continue;
            }
            let Some(offer) = self.repository.observed_room_creator_offer(room.id())? else { continue; };
            let Some(policy) = self.repository.room_recovery_current_policy(room.id())? else { continue; };
            let old = &policy.policy.data;
            let scope = db::RecoveryScope::Room { room: room.id(), leaf: old.holder, revision: old.revision };
            if !settings.allows(scope) || !room.local.as_ref().is_some_and(|own| own.data.id == old.holder)
                || !self.account_network_requested || self.endpoint.is_none()
            { continue; }
            let prepare = self.repository.room_recovery_holder_stage(room.id(), offer.selected.request)?;
            let choice = if prepare.is_none() {
                let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&room.roster, group::MAX_CONTROL)?);
                let exact = policy.validate(&room, roster)?;
                let direction = self.repository.selected_holder_direction(offer.selected)?.context("Маршрут смены не подготовлен")?;
                Some(RoomReplacementChoice::StageHolder { displayed: hex(&offer.checked(&exact, &direction)?.digest()) })
            } else if prepare.as_ref().is_some_and(|value| wall >= value.expires) {
                let turn = StreamTurn::bounded();
                self.holder_renewal_display(scope, settings.generation, &turn.0).ok().flatten()
                    .map(|(shown, _)| RoomReplacementChoice::RenewHolder { displayed: hex(&shown) })
            } else { None };
            output.push(RoomReplacementView { scope, title: room.title().to_owned(),
                allowed: settings.permitted(scope), show_permission: false, choice, changed: false });
        }
        Ok(output)
    }
}
