//! Responder admission for the independent, previously confirmed reader pair.
//! This service cannot install a Direct relationship or transfer a file.
use super::*;
use crate::ordered_dialog::runtime2::recovery_readout::StreamTurn;
use kilogram_protocol::recovery_room_v1 as recovery;
use std::sync::atomic::Ordering;

#[derive(Clone, PartialEq, Eq)]
pub(in crate::ordered_dialog::runtime2) struct RoomReaderAuthority {
    pub scope: db::RecoveryScope,
    pub generation: u64,
    pub side: recovery::Side,
    pub members: [recovery::Membership; 2],
    pub endpoints: [Id; 2],
    pub selected: recovery::SessionBinding,
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn room_reader_hello(
        &mut self, scope: db::RecoveryScope, generation: u64,
    ) -> Result<recovery::ReaderHello> {
        let db::RecoveryScope::Room { room, leaf, revision } = scope else { anyhow::bail!("Выбрана другая комната"); };
        let settings = self.repository.recovery_settings()?;
        ensure!(settings.generation == generation && settings.allows(scope));
        let old = self.repository.room_recovery_pinned_policy(room)?.context("Прежнее участие недоступно")?;
        let body = &old.policy.data;
        ensure!(body.revision == revision && leaf != body.holder && leaf != body.creator);
        let local = self.repository.group_record(room)?.context("Сохранённая комната недоступна")?;
        let route = self.repository.room_recovery_live_route(room, body.holder)?.context("Маршрут хранителя недоступен")?;
        let policy = recovery::Policy::verify(&old.policy, &old.receipts, &body.members, body.creator, body.roster)?;
        let digest = route.check(&policy)?;
        Ok(recovery::ReaderHello { room, policy: policy.digest(), holder: body.holder, reader: leaf,
            confirmed_pair: digest, retained: local.head, challenge: super::super::recovery_readout::challenge()? })
    }

    pub(in crate::ordered_dialog::runtime2) fn admit_room_reader(
        &mut self, hello: &recovery::ReaderHello, side: recovery::Side, expected: Option<db::RecoveryScope>,
        endpoint: Id, remote: Id, turn: &StreamTurn,
    ) -> Result<RoomReaderAuthority> {
        turn.check()?;
        let wall = now()?;
        let settings = self.repository.recovery_settings()?;
        ensure!(self.account_network_requested && self.local_scope_authorized && !self.needs_reopen
            && !self.stop.load(Ordering::Acquire) && self.route.lan().is_none()
            && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
            && self.endpoint.as_ref().is_some_and(|(_, addr)| addr.id.as_bytes() == &endpoint)
            && wall >= self.clock_high_water.load(Ordering::Acquire) && wall >= self.repository.account_profile()?.wall_high_water
            && !hooks::load()?.authority_read_failure, "Разрешение сверки комнаты изменилось");
        let record = self.repository.group_record(hello.room)?.context("Комната недоступна")?;
        let old = self.repository.room_recovery_pinned_policy(hello.room)?.context("Прежняя политика комнаты недоступна")?;
        let body = &old.policy.data;
        let policy = recovery::Policy::verify(&old.policy, &old.receipts, &body.members, body.creator, body.roster)?;
        let members = [policy.exact_member(hello.holder)?, policy.exact_member(hello.reader)?];
        let own = members[side.index()];
        let peer = members[1 - side.index()];
        let scope = db::RecoveryScope::Room { room: hello.room, leaf: own.leaf, revision: body.revision };
        ensure!(expected.is_none_or(|value| value == scope) && settings.allows(scope)
            && record.phase == Phase::Active && record.local.as_ref().is_some_and(|row| {
                row.data.id == own.leaf && record.roster.contains(row) && row.data.peer.device == own.device
                    && row.data.peer.certificate == own.floor.digest && &row.data.peer.account == own.floor.authority.as_bytes()
            }), "Участие в комнате больше не подтверждено");
        if side == recovery::Side::Other {
            ensure!(record.head == hello.retained, "Позиция читателя изменилась");
        } else {
            ensure!(record.roster.iter().any(|row| row.data.id == peer.leaf && row.data.peer.device == peer.device
                && row.data.peer.certificate == peer.floor.digest && &row.data.peer.account == peer.floor.authority.as_bytes()),
                "Участие читателя отозвано");
        }
        let route = self.repository.room_recovery_live_route(hello.room, peer.leaf)?.context("Подтверждённый маршрут комнаты недоступен")?;
        ensure!(route.own == own.leaf);
        let [Some(a), Some(b)] = route.confirmed.each_ref().map(Option::as_ref) else { anyhow::bail!("Маршрут ещё не подтверждён обеими сторонами"); };
        let selected = policy.check_reader_hello(hello, route.pair.each_ref(), [a, b])?;
        let mut endpoints = [remote; 2];
        endpoints[side.index()] = endpoint;
        Ok(RoomReaderAuthority { scope, generation: settings.generation, side, members, endpoints, selected })
    }

    fn current_room_reader(&mut self, hello: &recovery::ReaderHello, known: &RoomReaderAuthority, turn: &StreamTurn) -> Result<()> {
        let fresh = self.admit_room_reader(hello, known.side, Some(known.scope),
            known.endpoints[known.side.index()], known.endpoints[1 - known.side.index()], turn)?;
        ensure!(&fresh == known, "Граница сверки читателя изменилась");
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_room_reader(
        &mut self, hello: &recovery::ReaderHello, known: &RoomReaderAuthority,
        claim: recovery::SessionProof, turn: &StreamTurn,
    ) -> Result<Signed<recovery::SessionProof>> {
        self.current_room_reader(hello, known, turn)?;
        ensure!(claim.side == known.side && claim.selected == known.selected && claim.endpoints == known.endpoints);
        Ok(claim.sign(&self.group_signer(hello.room)?, known.members[claim.side.index()])?)
    }

    pub(in crate::ordered_dialog::runtime2) fn verify_room_reader(
        &mut self, hello: &recovery::ReaderHello, known: &RoomReaderAuthority,
        claim: recovery::SessionProof, proof: &Signed<recovery::SessionProof>, turn: &StreamTurn,
    ) -> Result<()> {
        self.current_room_reader(hello, known, turn)?;
        ensure!(claim.side != known.side && claim.selected == known.selected && claim.endpoints == known.endpoints);
        Ok(claim.verify(proof, known.members[claim.side.index()])?)
    }

    pub(in crate::ordered_dialog::runtime2) fn room_reader_result(
        &mut self, hello: &recovery::ReaderHello, known: &RoomReaderAuthority,
        claim: recovery::SessionProof, proof: &Signed<recovery::SessionProof>, turn: &StreamTurn,
    ) -> Result<(Option<recovery::ReaderDecision>, std::sync::Arc<std::sync::atomic::AtomicBool>)> {
        self.verify_room_reader(hello, known, claim, proof, turn)?;
        ensure!(known.side == recovery::Side::Holder);
        let result = if let Some(value) = self.repository.latest_room_recovery_commit(hello.room)? {
            let record = self.repository.group_record(hello.room)?.context("Комната больше недоступна")?;
            let pinned = self.repository.room_recovery_pinned_policy(hello.room)?.context("Прежняя политика комнаты недоступна")?;
            let old = &pinned.policy.data;
            let policy = recovery::Policy::verify(&pinned.policy, &pinned.receipts, &old.members, old.creator, old.roster)?;
            let proof = value.certificate();
            let change = record.creator_history.transition_to(proof.decision.data.stage.head)
                .context("Прежняя смена издателя больше не подтверждена")?;
            ensure!(record.creator() == change.after);
            proof.check(&policy, change.parent, old.roster, change.child, change.decision)?;
            let result = recovery::ReaderDecision { proof, canonical_commit: value.commit };
            result.check(&policy)?;
            Some(result)
        } else { None };
        let permit = self.recovery_proposal_permits.entry(known.scope)
            .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))).clone();
        Ok((result, permit))
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn observe_room_reader_result(
        &mut self, hello: &recovery::ReaderHello, known: &RoomReaderAuthority,
        value: recovery::ReaderDecision, turn: &StreamTurn,
    ) -> Result<()> {
        self.current_room_reader(hello, known, turn)?;
        ensure!(known.side == recovery::Side::Other);
        let wall = now()?;
        if self.repository.room_observed_reader_decision(hello.room)?.as_ref() != Some(&value) {
            let operation = db::AccountOperation::SaveRoomObservedReader(Box::new(db::groups::SaveObservedReaderDecision {
                scope: known.scope, settings_generation: known.generation, wall, retained: hello.retained, value: value.clone(),
            }));
            self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?, operation, turn)?;
        }
        let current = self.repository.group_record(hello.room)?.context("Комната недоступна")?;
        if current.head != value.proof.intent.data.parent { return Ok(()); }
        if current.kind()? == Kind::Channel {
            let epoch = self.repository.channel_epoch(hello.room, current.head)?;
            let digest = group::digest(b"room-recovery/1/decision", &group::encode(&value.proof.decision, group::MAX_CONTROL)?);
            if epoch.recovery_prefix(digest) != db::groups::RecoveryPrefix::Complete { return Ok(()); }
        }
        self.apply_room_reader_decision(known.scope, known.generation, value, None, shared_admin::random()?, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn apply_room_reader_decision(
        &mut self, scope: db::RecoveryScope, generation: u64, supplied: recovery::ReaderDecision,
        cut: Option<db::groups::ReaderGap>, action: Id, turn: &StreamTurn,
    ) -> Result<()> {
        turn.check()?;
        let db::RecoveryScope::Room { room, leaf, revision } = scope else { anyhow::bail!("Выбрана другая комната"); };
        let settings = self.repository.recovery_settings()?;
        let wall = now()?;
        ensure!(settings.generation == generation && settings.allows(scope) && self.local_scope_authorized
            && !self.needs_reopen && !self.stop.load(Ordering::Acquire)
            && wall >= self.clock_high_water.load(Ordering::Acquire) && wall >= self.repository.account_profile()?.wall_high_water
            && !hooks::load()?.authority_read_failure, "Участие в комнате больше не подтверждено");
        let before = self.repository.group_record(room)?.context("Сохранённая комната недоступна")?;
        let saved = self.repository.room_observed_reader_decision(room)?.context("Решение о комнате недоступно")?;
        ensure!(saved == supplied && before.head == saved.proof.intent.data.parent && before.phase == Phase::Active
            && before.local.as_ref().is_some_and(|own| own.data.id == leaf && before.roster.contains(own)),
            "Граница истории комнаты изменилась");
        let old_policy = self.repository.room_recovery_pinned_policy(room)?.context("Прежняя политика комнаты недоступна")?;
        ensure!(old_policy.policy.data.revision == revision);
        let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&before.roster, group::MAX_CONTROL)?);
        let policy = old_policy.validate(&before, roster)?;
        let (child, decision) = saved.check(&policy)?;
        let signed = &saved.proof;
        let removed = signed.intent.data.old_leaf;
        let added = signed.proof.leaf();
        let after = group::Roster::new(before.roster.iter().map(|member| {
            if member.data.id == removed { added.clone() } else { member.clone() }
        }).collect())?;
        let holder = before.roster.iter().find(|row| row.data.id == old_policy.policy.data.holder)
            .context("Прежний хранитель недоступен")?;
        let transition = super::super::groups_mls::Replacement { parent: before.head, before: &before.roster, after: &after,
            holder, removed, added, added_package: signed.intent.data.key_package };
        let work = self.group_protect(room)?;
        work.advance_replacement(&transition, child, &saved.canonical_commit)?;
        let mut change = Change::edit(before.clone())?;
        let record = &mut change.apply.record;
        record.head = child;
        record.roster = after;
        record.frontier = Default::default();
        record.record_creator_replacement(&before, added.data.peer, decision)?;
        let mut identity = self.scoped_room_for(&before)?.context("Сохранённое участие недоступно")?;
        identity.install_recovered_creator(record, super::super::scoped_rooms::ConfirmedMember::from_durable(
            old_policy.clone(), signed.clone(), record,
        )?)?;
        change.apply.secrets = SecretChange::Replace(super::super::scoped_rooms::combine(&identity, &work.storage_snapshot()?)?.to_vec());
        let channel = if before.kind()? == Kind::Channel {
            let mut state = self.channel_state(&before)?;
            state.membership = decision;
            state.cursors.retain(|cursor| record.roster.iter().any(|member| member.data.id == cursor.reader_leaf));
            Some(Box::new(db::groups::ChannelApply { state: Some(state),
                epochs: group::Limited::new(vec![db::groups::ChannelEpoch::new(child)])?, ..Default::default() }))
        } else { None };
        let operation = db::AccountOperation::ApplyContinuingRoomReader(Box::new(db::groups::ApplyContinuingReader {
            current_revision: before.revision, scope, settings_generation: generation, wall,
            evidence: db::groups::ReaderEvidence { old_policy, result: saved.proof, commit: saved.canonical_commit },
            accepted_gap: cut, group: Box::new(change.apply), channel,
        }));
        self.revoke_room_recovery_dispatches(room);
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок проверки комнаты")?, operation, turn)
    }
}

impl Owner2 {
    fn cut_inputs(&mut self, scope: db::RecoveryScope, generation: u64) -> Result<(Record, recovery::CutRole, recovery::CheckedIntent, recovery::ConfirmedCreatorLeaf)> {
        use recovery::CutRole;
        let db::RecoveryScope::Room { room, leaf, revision } = scope else { anyhow::bail!("Выбрана другая комната"); };
        let settings = self.repository.recovery_settings()?;
        let wall = now()?;
        ensure!(settings.generation == generation && settings.allows(scope) && self.local_scope_authorized
            && self.account_network_requested && !self.needs_reopen && !self.stop.load(Ordering::Acquire)
            && self.route.lan().is_none() && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
            && wall >= self.clock_high_water.load(Ordering::Acquire) && wall >= self.repository.account_profile()?.wall_high_water
            && !hooks::load()?.authority_read_failure, "Разрешение для границы канала изменилось");
        let record = self.repository.group_record(room)?.context("Канал недоступен")?;
        let own = record.local.as_ref().filter(|row| record.roster.contains(row)).context("Участие в канале изменилось")?;
        ensure!(record.kind()? == Kind::Channel && record.phase == Phase::Active);
        let (role, anchor, result) = if let Some(active) = self.repository.active_creator_continuation(room)? {
            ensure!(active.scope == scope);
            active.checked(&record)?;
            (CutRole::Creator, active.prior.clone(), active.certificate.clone())
        } else {
            let pinned = self.repository.room_recovery_pinned_policy(room)?.context("Согласованная политика канала недоступна")?;
            let old = &pinned.policy.data;
            ensure!(own.data.id == leaf && old.revision == revision && leaf != old.creator && old.allow_cut);
            if old.holder == leaf {
                let result = self.repository.latest_room_recovery_commit(room)?.context("Смена издателя ещё не подтверждена")?;
                (CutRole::Holder, pinned, result.certificate())
            } else {
                let selected = self.repository.room_observed_reader_decision(room)?.context("Смена издателя ещё не подтверждена")?;
                (CutRole::Reader, pinned, selected.proof)
            }
        };
        let old = &anchor.policy.data;
        let policy = recovery::Policy::verify(&anchor.policy, &anchor.receipts, &old.members, old.creator, old.roster)?;
        let checked = policy.check_creator_successor(&result.intent, &result.proof, old.head, old.roster, result.intent.data.key_package)?;
        checked.check_stage(&result.holder_stage, &result.candidate_stage)?;
        let decision = checked.check_decision(&result.holder_stage.data, &result.decision)?;
        if role == CutRole::Reader {
            ensure!(record.head == result.intent.data.parent, "Нужно восстановить участие с нового ключевого пакета");
        } else {
            let change = record.creator_history.transition_to(result.holder_stage.data.head).context("Смена издателя больше не подтверждена")?;
            ensure!(change.decision == decision && record.creator() == change.after);
        }
        Ok((record, role, checked, result))
    }

    fn room_cut_capture(&mut self, scope: db::RecoveryScope, generation: u64) -> Result<(recovery::Cut, recovery::CheckedIntent, recovery::ConfirmedCreatorLeaf)> {
        let (record, role, checked, result) = self.cut_inputs(scope, generation)?;
        ensure!(role == recovery::CutRole::Reader);
        let db::RecoveryScope::Room { leaf, revision, .. } = scope else { unreachable!("Room scope checked above") };
        let epoch = self.repository.channel_epoch(record.id(), record.head)?;
        let decision = checked.check_decision(&result.holder_stage.data, &result.decision)?;
        ensure!(epoch.recovery_prefix(decision) == db::groups::RecoveryPrefix::UnknownSuffix,
            "Граница не требует разрыва или известно другое решение канала");
        let cursor = epoch.positions.last().map(|position| recovery::ReaderPosition {
            epoch: record.head.epoch, height: position.sequence, event: position.event,
        });
        let known_gap_digest = epoch.prefix.as_ref().map(|prefix| {
            group::encode(prefix, group::MAX_CONTROL).map(|raw| group::digest(b"kg/room-recovery/known-prefix/v1", &raw))
        }).transpose()?;
        let previous = self.repository.room_cut_progress(record.id())?.into_iter().find(|row| row.reader.data.reader == leaf);
        let capture_revision = previous.as_ref().map_or(Some(1), |row| row.reader.data.revision.checked_add(1))
            .context("Версии границы канала исчерпаны")?;
        let value = recovery::Cut { room: record.id(), genesis: result.intent.data.genesis,
            decision, policy_revision: revision, reader: leaf, from: record.head, cursor,
            to: result.holder_stage.data.head, commit: result.holder_stage.data.commit,
            known_gap_digest, revision: capture_revision };
        Ok((value, checked, result))
    }

    pub(in crate::ordered_dialog::runtime2) fn accept_room_reader_cut(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id,
    ) -> Result<()> {
        let (capture, checked, result) = self.room_cut_capture(scope, generation)?;
        ensure!(capture.selection()? == displayed, "Граница истории канала изменилась");
        let previous = self.repository.room_cut_progress(capture.room)?.into_iter().find(|row| row.reader.data.reader == capture.reader);
        let reader = checked.sign_cut_vote(&capture, &result.decision, recovery::CutRole::Reader, &self.group_signer(capture.room)?)?;
        let value = db::groups::RoomCutProgress { reader, holder: None, creator: None };
        let turn = StreamTurn::bounded();
        self.store_room_cut(scope, generation, previous.as_ref(), value, action, &turn.0)
    }

    pub(in crate::ordered_dialog::runtime2) fn endorse_room_reader_cut(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id,
    ) -> Result<()> {
        let (record, role, checked, result) = self.cut_inputs(scope, generation)?;
        ensure!(role != recovery::CutRole::Reader);
        let previous = self.repository.room_cut_progress(record.id())?.into_iter().find(|row| row.reader.data.selection().ok() == Some(displayed))
            .context("Показанная граница канала изменилась")?;
        let mut next = previous.clone();
        let vote = checked.sign_cut_vote(&previous.reader.data, &result.decision, role, &self.group_signer(record.id())?)?;
        match role {
            recovery::CutRole::Creator => {
                ensure!(next.holder.is_some());
                if next.creator.as_ref() == Some(&vote) { return Ok(()); }
                next.creator = Some(vote);
            }
            recovery::CutRole::Holder => {
                if next.holder.as_ref() == Some(&vote) { return Ok(()); }
                next.holder = Some(vote);
            }
            recovery::CutRole::Reader => unreachable!("Reader has a separate local choice"),
        }
        let turn = StreamTurn::bounded();
        self.store_room_cut(scope, generation, Some(&previous), next, action, &turn.0)
    }

    fn store_room_cut(&mut self, scope: db::RecoveryScope, generation: u64, previous: Option<&db::groups::RoomCutProgress>,
        value: db::groups::RoomCutProgress, action: Id, turn: &StreamTurn) -> Result<()> {
        let wall = now()?;
        let work = db::AccountOperation::SaveRoomCut(Box::new(db::groups::SaveRoomCutProgress {
            scope, settings_generation: generation, expected_stamp: previous.map(db::groups::RoomCutProgress::stamp).transpose()?, wall, value,
        }));
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок проверки границы")?, work, turn)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::ordered_dialog::runtime2) struct RoomCutAuthority {
    pub scope: db::RecoveryScope,
    pub generation: u64,
    pub side: recovery::Side,
    pub members: [recovery::Membership; 2],
    pub endpoints: [Id; 2],
    pub selected: recovery::SessionBinding,
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn outgoing_room_cut(
        &mut self, scope: db::RecoveryScope, generation: u64, for_creator: bool,
    ) -> Result<Option<(recovery::CutHello, db::groups::RoomCutProgress)>> {
        let (record, role, _, result) = self.cut_inputs(scope, generation)?;
        let selection = if for_creator {
            ensure!(role == recovery::CutRole::Holder);
            let Some(row) = self.repository.room_cut_progress(record.id())?.into_iter()
                .find(|row| row.holder.is_some() && row.creator.is_none()) else { return Ok(None); };
            let change = record.creator_history.transition_to(result.holder_stage.data.head).context("Смена издателя изменилась")?;
            let own = record.local.as_ref().context("Участие хранителя недоступно")?;
            let peer = recovery::CutPeer::Creator { room: record.id(), decision: change.decision,
                holder: own.data.id, creator: result.proof.leaf().data.id, challenge: super::super::recovery_readout::challenge()? };
            (peer, row)
        } else {
            ensure!(role == recovery::CutRole::Reader);
            let hello = self.room_reader_hello(scope, generation)?;
            let Some(row) = self.repository.room_cut_progress(record.id())?.into_iter()
                .find(|row| row.reader.data.reader == hello.reader && row.creator.is_none()) else { return Ok(None); };
            let (mut current, _, _) = self.room_cut_capture(scope, generation)?;
            current.revision = row.reader.data.revision;
            if current != row.reader.data { return Ok(None); }
            (recovery::CutPeer::Reader(hello), db::groups::RoomCutProgress { reader: row.reader, holder: None, creator: None })
        };
        let (peer, value) = selection;
        Ok(Some((recovery::CutHello { selection: value.reader.data.selection()?, peer }, value)))
    }

    pub(in crate::ordered_dialog::runtime2) fn admit_room_cut(
        &mut self, hello: &recovery::CutHello, side: recovery::Side, expected: Option<db::RecoveryScope>,
        endpoint: Id, remote: Id, turn: &StreamTurn,
    ) -> Result<RoomCutAuthority> {
        if let recovery::CutPeer::Reader(value) = &hello.peer {
            let active = self.admit_room_reader(value, side, expected, endpoint, remote, turn)?;
            return Ok(RoomCutAuthority { scope: active.scope, generation: active.generation, side, members: active.members,
                endpoints: active.endpoints, selected: hello.reader_session(active.selected)? });
        }
        turn.check()?;
        let recovery::CutPeer::Creator { room, decision, holder, creator, .. } = &hello.peer else { unreachable!() };
        let settings = self.repository.recovery_settings()?;
        ensure!(self.endpoint.as_ref().is_some_and(|(_, addr)| addr.id.as_bytes() == &endpoint));
        let (scope, pinned) = if side == recovery::Side::Holder {
            let active = self.repository.active_creator_continuation(*room)?.context("Продолжение для нового издателя недоступно")?;
            (active.scope, active.prior.clone())
        } else {
            let pinned = self.repository.room_recovery_pinned_policy(*room)?.context("Прежнее участие недоступно")?;
            (db::RecoveryScope::Room { room: *room, leaf: *holder, revision: pinned.policy.data.revision }, pinned)
        };
        ensure!(expected.is_none_or(|value| value == scope));
        let (current, role, _, result) = self.cut_inputs(scope, settings.generation)?;
        ensure!((side == recovery::Side::Holder && role == recovery::CutRole::Creator)
            || (side == recovery::Side::Other && role == recovery::CutRole::Holder));
        let body = &pinned.policy.data;
        let policy = recovery::Policy::verify(&pinned.policy, &pinned.receipts, &body.members, body.creator, body.roster)?;
        let (selected, publisher) = policy.check_creator_cut_session(hello, &result, *decision)?;
        let holder = policy.exact_member(*holder)?;
        ensure!(*creator == publisher.leaf && [publisher, holder].iter().all(|member| current.roster.iter().any(|row| {
            row.data.id == member.leaf && row.data.peer.device == member.device && row.data.peer.certificate == member.floor.digest
                && &row.data.peer.account == member.floor.authority.as_bytes()
        })), "Роли согласования границы изменились");
        let mut endpoints = [remote; 2];
        endpoints[side.index()] = endpoint;
        Ok(RoomCutAuthority { scope, generation: settings.generation, side, members: [publisher, holder], endpoints, selected })
    }

    fn current_room_cut(&mut self, hello: &recovery::CutHello, known: &RoomCutAuthority, turn: &StreamTurn) -> Result<()> {
        let checked = self.admit_room_cut(hello, known.side, Some(known.scope), known.endpoints[known.side.index()],
            known.endpoints[1 - known.side.index()], turn)?;
        ensure!(&checked == known, "Показанная граница канала изменилась");
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_room_cut_session(&mut self, hello: &recovery::CutHello, known: &RoomCutAuthority,
        claim: recovery::SessionProof, turn: &StreamTurn) -> Result<Signed<recovery::SessionProof>> {
        self.current_room_cut(hello, known, turn)?;
        ensure!(claim.side == known.side && claim.selected == known.selected && claim.endpoints == known.endpoints);
        Ok(claim.sign(&self.group_signer(known.selected.room)?, known.members[claim.side.index()])?)
    }

    pub(in crate::ordered_dialog::runtime2) fn verify_room_cut_session(&mut self, hello: &recovery::CutHello, known: &RoomCutAuthority,
        claim: recovery::SessionProof, proof: &Signed<recovery::SessionProof>, turn: &StreamTurn) -> Result<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        self.current_room_cut(hello, known, turn)?;
        ensure!(claim.side != known.side && claim.selected == known.selected && claim.endpoints == known.endpoints);
        claim.verify(proof, known.members[claim.side.index()])?;
        Ok(self.recovery_proposal_permits.entry(known.scope)
            .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))).clone())
    }

    pub(in crate::ordered_dialog::runtime2) fn read_or_store_room_cut(&mut self, hello: &recovery::CutHello, known: &RoomCutAuthority,
        expected: recovery::SessionProof, proof: &Signed<recovery::SessionProof>, value: db::groups::RoomCutProgress,
        turn: &StreamTurn) -> Result<(db::groups::RoomCutProgress, std::sync::Arc<std::sync::atomic::AtomicBool>)> {
        let permit = self.verify_room_cut_session(hello, known, expected, proof, turn)?;
        ensure!(known.side == recovery::Side::Holder && value.reader.data.selection()? == hello.selection);
        let (record, role, checked, decision) = self.cut_inputs(known.scope, known.generation)?;
        match (&hello.peer, role) {
            (recovery::CutPeer::Reader(reader), recovery::CutRole::Holder) => {
                ensure!(value.reader.data.reader == reader.reader && value.holder.is_none() && value.creator.is_none());
            }
            (recovery::CutPeer::Creator { .. }, recovery::CutRole::Creator) => ensure!(value.holder.is_some() && value.creator.is_none()),
            _ => anyhow::bail!("Ответ относится к другой роли канала"),
        }
        value.checked(&checked, &decision.decision)?;
        let previous = self.repository.room_cut_progress(record.id())?.into_iter().find(|row| row.reader.data.reader == value.reader.data.reader);
        if let Some(saved) = &previous && saved.reader == value.reader { return Ok((saved.clone(), permit)); }
        self.store_room_cut(known.scope, known.generation, previous.as_ref(), value.clone(), shared_admin::random()?, turn)?;
        Ok((value, permit))
    }

    pub(in crate::ordered_dialog::runtime2) fn accept_room_cut_readback(&mut self, hello: &recovery::CutHello, known: &RoomCutAuthority,
        seen: db::groups::RoomCutProgress, turn: &StreamTurn) -> Result<()> {
        self.current_room_cut(hello, known, turn)?;
        ensure!(known.side == recovery::Side::Other && seen.reader.data.selection()? == hello.selection);
        let (record, role, checked, result) = self.cut_inputs(known.scope, known.generation)?;
        seen.checked(&checked, &result.decision)?;
        let previous = self.repository.room_cut_progress(record.id())?.into_iter().find(|row| row.reader.data.reader == seen.reader.data.reader)
            .context("Прежняя граница канала недоступна")?;
        ensure!(previous.reader == seen.reader, "Ответ относится к другой границе канала");
        if previous != seen {
            self.store_room_cut(known.scope, known.generation, Some(&previous), seen.clone(), shared_admin::random()?, turn)?;
        }
        if role == recovery::CutRole::Reader && let Some(boundary) = seen.proof() {
            let decision = self.repository.room_observed_reader_decision(record.id())?.context("Смена издателя недоступна")?;
            self.apply_room_reader_decision(known.scope, known.generation, decision, Some(boundary), shared_admin::random()?, turn)?;
        }
        Ok(())
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn room_cut_views(
        &mut self, generation: u64,
    ) -> Result<Vec<crate::peer_app::RoomReplacementView>> {
        use crate::peer_app::{RoomReplacementChoice as Choice, RoomReplacementView};
        let current = self.repository.recovery_settings()?;
        let mut output = Vec::new();
        for scope in current.room_grants() {
            let db::RecoveryScope::Room { room, leaf, .. } = scope else { continue; };
            let Some(record) = self.repository.group_record(room)? else { continue; };
            if record.kind()? != Kind::Channel || record.phase != Phase::Active { continue; }
            let snapshots = self.repository.room_cut_progress(room)?;
            if let Ok((_, role, _, _)) = self.cut_inputs(scope, generation) {
                let mut visible = Vec::new();
                match role {
                    recovery::CutRole::Reader => {
                        if let Ok((capture, _, _)) = self.room_cut_capture(scope, generation) {
                            let pending = snapshots.iter().any(|row| {
                                let mut shown = capture.clone();
                                shown.revision = row.reader.data.revision;
                                row.reader.data == shown
                            });
                            if !pending {
                                visible.push(Choice::RequestCut {
                                    displayed: hex(&capture.selection()?), saved_through: capture.cursor.map(|point| point.height),
                                });
                            }
                        }
                    }
                    recovery::CutRole::Holder | recovery::CutRole::Creator => {
                        for row in &snapshots {
                            let may_approve = if role == recovery::CutRole::Holder { row.holder.is_none() }
                                else { row.holder.is_some() && row.creator.is_none() };
                            let reader = row.reader.data.reader;
                            if !may_approve || reader == leaf { continue; }
                            let Some(index) = record.roster.iter().position(|member| member.data.id == reader) else { continue; };
                            visible.push(Choice::ApproveCut { displayed: hex(&row.reader.data.selection()?),
                                saved_through: row.reader.data.cursor.map(|point| point.height), reader_position: index + 1 });
                        }
                    }
                }
                for choice in visible {
                    output.push(RoomReplacementView { scope, title: record.title().to_owned(),
                        allowed: current.permitted(scope), show_permission: false, choice: Some(choice), changed: false });
                }
            }
        }
        Ok(output)
    }
}
