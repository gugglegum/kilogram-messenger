//! Prepare one exact replacement in a disposable MLS workspace. A staged
//! result never grants an active role and never returns its sealed Welcome.
use super::*;
use crate::ordered_dialog::runtime2::{
    groups_mls::Replacement, recovery_readout::StreamTurn,
};
use kilogram_protocol::recovery_room_v1 as recovery;
use std::sync::atomic::Ordering;

pub(in crate::ordered_dialog::runtime2) struct RoomHolderIntent {
    pub intent: Signed<recovery::Intent>,
    pub successor: recovery::SuccessorLeafProof,
    pub key_package: group::Limited<u8, { group::MAX_CONTROL }>,
}

/// The authenticated room session must bind the actual request and selected
/// display before passing this stamp. The Owner rechecks the same selection.
pub(in crate::ordered_dialog::runtime2) struct RoomHolderApproval {
    pub scope: db::RecoveryScope,
    pub settings_generation: u64,
    pub endpoint: Id,
    pub displayed: Id,
    pub expires: u64,
}

impl Owner2 {
    pub(super) fn current_holder(
        &mut self,
        approval: &RoomHolderApproval,
        turn: &StreamTurn,
    ) -> Result<(Record, db::groups::RecoveryPolicyProof, u64)> {
        turn.check()?;
        let db::RecoveryScope::Room {
            room,
            leaf,
            revision,
        } = approval.scope
        else {
            anyhow::bail!("Выбрана другая комната");
        };
        let wall = now()?;
        let settings = self.repository.recovery_settings()?;
        ensure!(
            !self.stop.load(Ordering::Acquire)
                && !self.needs_reopen
                && wall < approval.expires
                && wall >= self.clock_high_water.load(Ordering::Acquire)
                && wall >= self.repository.account_profile()?.wall_high_water
                && self.local_scope_authorized
                && self.account_network_requested
                && self.route.lan().is_none()
                && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
                && self
                    .endpoint
                    .as_ref()
                    .is_some_and(|(_, addr)| addr.id.as_bytes() == &approval.endpoint)
                && settings.generation == approval.settings_generation
                && settings.allows(approval.scope)
                && !hooks::load()?.authority_read_failure,
            "Разрешение на восстановление комнаты изменилось"
        );
        let record = self
            .repository
            .group_record(room)?
            .context("Комната недоступна")?;
        let pinned = self
            .repository
            .room_recovery_current_policy(room)?
            .context("Политика восстановления изменилась")?;
        let own = self.group_self_for(&record)?;
        ensure!(
            record.phase == Phase::Active
                && record
                    .local
                    .as_ref()
                    .is_some_and(|row| row.data.peer == own && row.data.id == leaf)
                && pinned.policy.data.holder == leaf
                && pinned.policy.data.revision == revision,
            "Участие хранителя больше не подтверждено"
        );
        Ok((record, pinned, wall))
    }

    pub(in crate::ordered_dialog::runtime2) fn stage_room_creator_exact(
        &mut self,
        approval: &RoomHolderApproval,
        candidate: RoomHolderIntent,
        action: Id,
        turn: &StreamTurn,
    ) -> Result<Signed<recovery::Stage>> {
        let (record, pinned, wall) = self.current_holder(approval, turn)?;
        let policy_data = &pinned.policy.data;
        let policy = recovery::Policy::verify(
            &pinned.policy,
            &pinned.receipts,
            &policy_data.members,
            policy_data.creator,
            policy_data.roster,
        )?;
        let package = group::digest(b"kg/room-recovery/key-package/v1", &candidate.key_package);
        let checked = policy.check_creator_successor(
            &candidate.intent,
            &candidate.successor,
            record.head,
            policy_data.roster,
            package,
        )?;
        ensure!(
            checked.digest() == approval.displayed,
            "Показанная смена создателя изменилась"
        );
        if let Some(saved) = self
            .repository
            .room_recovery_holder_stage(record.id(), candidate.intent.data.request)?
        {
            ensure!(
                saved.intent == candidate.intent
                    && saved.successor == candidate.successor
                    && saved.key_package == candidate.key_package
                    && wall < saved.expires,
                "Требуется сверить прежнее решение о комнате"
            );
            return Ok(saved.stage.clone());
        }
        let holder = record
            .local
            .as_ref()
            .context("Участие хранителя недоступно")?;
        let before = &record.roster;
        let removed = candidate.intent.data.old_leaf;
        let added = candidate.successor.leaf();
        let after = group::Roster::new(
            before
                .iter()
                .map(|leaf| {
                    if leaf.data.id == removed {
                        added.clone()
                    } else {
                        leaf.clone()
                    }
                })
                .collect(),
        )?;
        let args = Replacement {
            parent: record.head,
            before,
            after: &after,
            holder,
            removed,
            added,
            added_package: package,
        };
        let provider = self.repository.group_secrets(record.id())?.context("Состояние MLS недоступно")?;
        let predecessor = group::digest(b"kg/room-recovery/staged-provider/v1", &provider);
        let work = self.group_protect(record.id())?;
        let stage = work.replace_leaf(&args, &candidate.key_package)?;
        let body = recovery::Stage {
            intent: checked.digest(),
            head: stage.head,
            roster: group::digest(
                b"kg/room-recovery/roster/v1",
                &group::encode(&after, group::MAX_CONTROL)?,
            ),
            commit: group::digest(b"kg/room-recovery/commit/v1", &stage.commit),
            welcome: group::digest(b"kg/room-recovery/welcome/v1", &stage.welcome),
        };
        let signed = checked.sign_stage(&self.group_signer(record.id())?, body, true)?;
        let expires = approval.expires.min(
            wall.checked_add(10 * 60)
                .context("Срок подготовки комнаты")?,
        );
        let material = recovery::CreatorStageMaterial { origin: pinned.policy.data.scoped_recovery_opening(),
            before: before.clone(), after };
        let saved = db::groups::RoomHolderStage::from_staged(
            record.revision,
            predecessor,
            wall,
            expires,
            candidate.intent,
            candidate.successor,
            candidate.key_package,
            signed.clone(),
            material,
            group::Limited::new(stage.commit)?,
            group::Limited::new(stage.welcome)?,
            work.storage_snapshot()?,
        )?;
        let operation =
            db::AccountOperation::StageRoomCreator(Box::new(db::groups::StoreRoomHolderStage {
                scope: approval.scope,
                settings_generation: approval.settings_generation,
                proof: saved,
                wall,
            }));
        self.commit_room_recovery_work(action, wall, expires, operation, turn)?;
        Ok(signed)
    }

    pub(super) fn commit_room_recovery_work(
        &mut self,
        action: Id,
        wall: u64,
        expires: u64,
        operation: db::AccountOperation,
        turn: &StreamTurn,
    ) -> Result<()> {
        let generation = self.repository.generation();
        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let result = self
            .repository
            .account_commit(generation, action, operation, &mut || {
                if turn.check().is_err()
                    || stop.load(Ordering::Acquire)
                    || now().map_or(true, |at| {
                        at < wall || at < clock.load(Ordering::Acquire) || at >= expires
                    })
                    || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
                {
                    return Err(db::Error::PolicyRejected(
                        "room recovery permission no longer current",
                    ));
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
    pub(in crate::ordered_dialog::runtime2) fn commit_room_creator_exact(
        &mut self,
        approval: &RoomHolderApproval,
        request: group::RequestId,
        confirmed: Signed<recovery::Stage>,
        action: Id,
        turn: &StreamTurn,
    ) -> Result<()> {
        let (record, pinned, wall) = self.current_holder(approval, turn)?;
        let stage = self
            .repository
            .room_recovery_holder_stage(record.id(), request)?
            .context("Ожидаемая подготовка комнаты недоступна")?;
        let value = &pinned.policy.data;
        let policy = recovery::Policy::verify(
            &pinned.policy,
            &pinned.receipts,
            &value.members,
            value.creator,
            value.roster,
        )?;
        let package = group::digest(b"kg/room-recovery/key-package/v1", &stage.key_package);
        let checked = policy.check_creator_successor(
            &stage.intent,
            &stage.successor,
            record.head,
            value.roster,
            package,
        )?;
        ensure!(
            checked.digest() == approval.displayed,
            "Показанная смена создателя изменилась"
        );
        let authorized_until = if wall < stage.expires {
            stage.expires
        } else {
            let ready = self.repository.ready_room_holder_commit(record.id())?.context("Согласия для продления недоступны")?;
            ensure!(ready.candidate == confirmed && ready.scope == approval.scope
                && ready.settings_generation == approval.settings_generation, "Подтверждённое продление изменилось");
            self.checked_holder_renewal(&stage, &checked, &ready, wall)?
        };
        let signer = self.group_signer(record.id())?;
        let decision = checked.decide(&signer, &stage.stage, &confirmed)?;
        let digest = checked.check_decision(&stage.stage.data, &decision)?;
        let child = stage.stage.data.head;
        let peer = stage.successor.leaf().data.peer;
        let certificate = recovery::ConfirmedCreatorLeaf {
            proof: stage.successor.clone(),
            intent: stage.intent.clone(),
            holder_stage: stage.stage.clone(),
            candidate_stage: confirmed.clone(),
            decision: decision.clone(),
        };
        let mut change = Change::edit(record.clone())?;
        let proposed = &mut change.apply.record;
        proposed.head = child;
        proposed.roster = stage.material.after.clone();
        proposed.frontier = Default::default();
        proposed.record_creator_replacement(&record, peer, digest)?;
        let proof = super::super::scoped_rooms::ConfirmedMember::from_durable(
            pinned,
            certificate,
            proposed,
        )?;
        let mut identity = self
            .scoped_room_for(&record)?
            .context("Контекстная комната недоступна")?;
        identity.install_recovered_creator(proposed, proof)?;
        change.apply.secrets = SecretChange::Replace(
            super::super::scoped_rooms::combine(&identity, &stage.provider())?.to_vec(),
        );
        let channel = if record.kind()? == Kind::Channel {
            let mut state = self.channel_state(&record)?;
            state.membership = digest;
            state.cursors.retain(|cursor| {
                proposed
                    .roster
                    .iter()
                    .any(|leaf| leaf.data.id == cursor.reader_leaf && leaf.data.peer != peer)
            });
            Some(Box::new(db::groups::ChannelApply {
                state: Some(state),
                epochs: group::Limited::new(vec![db::groups::ChannelEpoch::new(child)])?,
                ..Default::default()
            }))
        } else {
            None
        };
        let operation =
            db::AccountOperation::ReplaceRoomCreator(Box::new(db::groups::ReplaceCreator {
                expected_revision: record.revision,
                wall,
                settings_generation: approval.settings_generation,
                intent: stage.intent.clone(),
                successor: stage.successor.clone(),
                key_package: stage.key_package.clone(),
                stage: stage.stage.clone(),
                confirmed,
                decision,
                commit: stage.commit.clone(),
                welcome: stage.welcome.clone(),
                group: Box::new(change.apply),
                channel,
            }));
        self.commit_room_recovery_work(
            action,
            wall,
            approval.expires.min(authorized_until),
            operation,
            turn,
        )
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn approve_observed_room_creator_offer(
        &mut self,
        scope: db::RecoveryScope,
        settings_generation: u64,
        displayed: Id,
        action: Id,
    ) -> Result<()> {
        self.stage_observed_creator_offer(scope, settings_generation, displayed, action, 10 * 60)
    }

    #[cfg(test)]
    pub(in crate::ordered_dialog::runtime2) fn stage_room_for_actual_expiry(
        &mut self, scope: db::RecoveryScope, settings_generation: u64, displayed: Id, action: Id,
    ) -> Result<()> {
        self.stage_observed_creator_offer(scope, settings_generation, displayed, action, 15)
    }

    fn stage_observed_creator_offer(&mut self, scope: db::RecoveryScope, settings_generation: u64,
        displayed: Id, action: Id, consent_seconds: u64,
    ) -> Result<()> {
        let db::RecoveryScope::Room { room, .. } = scope else { anyhow::bail!("Выбрана другая комната"); };
        let endpoint = self.endpoint.as_ref().map(|(_, address)| *address.id.as_bytes())
            .context("Устройство пока недоступно")?;
        let wall = now()?;
        let approval = RoomHolderApproval {
            scope, settings_generation, endpoint, displayed,
            expires: wall.checked_add(consent_seconds).context("Срок согласия хранителя")?,
        };
        let turn = StreamTurn::bounded();
        let (record, proof, _) = self.current_holder(&approval, &turn.0)?;
        let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&record.roster, group::MAX_CONTROL)?);
        let policy = proof.validate(&record, roster)?;
        let value = self.repository.observed_room_creator_offer(room)?.context("Предложение создателя недоступно")?;
        let direction = self.repository.selected_holder_direction(value.selected)?.context("Маршрут смены не подготовлен")?;
        let exact = value.checked(&policy, &direction)?;
        ensure!(displayed == exact.digest(), "Показанная смена создателя изменилась");
        self.stage_room_creator_exact(&approval, RoomHolderIntent {
            intent: value.offer.intent, successor: value.candidate, key_package: value.offer.package,
        }, action, &turn.0)?;
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn pending_room_install(
        &mut self,
        stamp: crate::ordered_dialog::runtime2::account_rendezvous::AuthorityStamp,
    ) -> Result<Option<db::groups::ReadyHolderCommit>> {
        if !self.recovery_network_stamp_current(stamp)? { return Ok(None); }
        let wall = now()?;
        let preferences = self.repository.recovery_settings()?;
        for record in self.repository.group_records()? {
            if record.phase != Phase::Active { continue; }
            let Some(ready) = self.repository.ready_room_holder_commit(record.id())? else { continue; };
            if ready.settings_generation != stamp.settings_generation || !preferences.allows(ready.scope) { continue; }
            let Some(policy) = self.repository.room_recovery_current_policy(record.id())? else { continue; };
            let db::RecoveryScope::Room { room, leaf, revision } = ready.scope else { continue; };
            if room != record.id() || policy.policy.data.holder != leaf || policy.policy.data.revision != revision { continue; }
            let Some(stage) = self.repository.room_recovery_holder_stage(record.id(), ready.request)? else { continue; };
            if self.holder_commit_deadline(&record, &policy, &stage, &ready, wall).is_err() { continue; }
            self.revoke_room_recovery_dispatches(room);
            return Ok(Some(ready));
        }
        Ok(None)
    }

    pub(in crate::ordered_dialog::runtime2) fn install_room_after_quiescence(
        &mut self,
        stamp: crate::ordered_dialog::runtime2::account_rendezvous::AuthorityStamp,
        drained: crate::ordered_dialog::runtime2::account_rendezvous::QuiescedRoomInstall,
    ) -> Result<()> {
        let ready = drained.into_ready();
        let db::RecoveryScope::Room { room, .. } = ready.scope else { anyhow::bail!("Выбрана другая комната"); };
        if !self.recovery_network_stamp_current(stamp)? { return Ok(()); }
        let Some(retained) = self.repository.ready_room_holder_commit(room)? else { return Ok(()); };
        ensure!(retained.scope == ready.scope && retained.request == ready.request && retained.displayed == ready.displayed
            && retained.settings_generation == stamp.settings_generation && retained.candidate == ready.candidate
            && retained.renewed == ready.renewed,
            "Подтверждённая смена создателя изменилась");
        let Some(stage) = self.repository.room_recovery_holder_stage(room, ready.request)? else { return Ok(()); };
        let record = self.repository.group_record(room)?.context("Комната недоступна")?;
        let policy = self.repository.room_recovery_current_policy(room)?.context("Политика комнаты изменилась")?;
        let Ok(expires) = self.holder_commit_deadline(&record, &policy, &stage, &ready, now()?) else { return Ok(()); };
        let approval = RoomHolderApproval { scope: ready.scope, settings_generation: stamp.settings_generation,
            endpoint: stamp.endpoint, displayed: ready.displayed, expires };
        let turn = StreamTurn::bounded();
        self.commit_room_creator_exact(&approval, ready.request, ready.candidate, shared_admin::random()?, &turn.0)
    }
}

impl Owner2 {
    fn checked_holder_renewal(&self, stage: &db::groups::RoomHolderStage, checked: &recovery::CheckedIntent,
        ready: &db::groups::ReadyHolderCommit, wall: u64) -> Result<u64> {
        if let Some([holder, _]) = &ready.renewed {
            ensure!(self.repository.room_holder_choice(stage.intent.data.room)?.as_ref() == Some(holder),
                "Согласие хранителя изменилось");
        }
        Ok(ready.authorization_until(stage, checked, wall)?)
    }

    fn holder_commit_deadline(&self, record: &Record, policy: &db::groups::RecoveryPolicyProof,
        stage: &db::groups::RoomHolderStage, ready: &db::groups::ReadyHolderCommit, wall: u64) -> Result<u64> {
        let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&record.roster, group::MAX_CONTROL)?);
        let verified = policy.validate(record, roster)?;
        let package = group::digest(b"kg/room-recovery/key-package/v1", &stage.key_package);
        let checked = verified.check_creator_successor(&stage.intent, &stage.successor, record.head, roster, package)?;
        self.checked_holder_renewal(stage, &checked, ready, wall)
    }
}
