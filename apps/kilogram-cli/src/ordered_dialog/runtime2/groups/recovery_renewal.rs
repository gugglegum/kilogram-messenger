//! Reconcile an expired staged change on its successor route, without
//! starting a second replacement or renewing the old publication route.
use super::*;

impl Owner2 {
    fn holder_renewal_inputs(&mut self, scope: db::RecoveryScope, generation: u64, turn: &StreamTurn)
    -> Result<(Record, db::groups::RoomHolderStage, recovery::CheckedIntent, u64)> {
        use super::super::recovery_holder::RoomHolderApproval;
        let db::RecoveryScope::Room { room, .. } = scope else { anyhow::bail!("Выбрана другая комната"); };
        let offer = self.repository.observed_room_creator_offer(room)?.context("Предложение смены недоступно")?;
        let stage = self.repository.room_recovery_holder_stage(room, offer.selected.request)?
            .context("Точная подготовленная смена недоступна")?;
        let endpoint = self.endpoint.as_ref().map(|(_, address)| *address.id.as_bytes()).context("Подключение закрыто")?;
        let wall = now()?;
        let approval = RoomHolderApproval {
            scope, settings_generation: generation, endpoint,
            displayed: stage.stage.data.intent, expires: wall.checked_add(15).context("Срок проверки комнаты")?,
        };
        let (record, pinned, wall) = self.current_holder(&approval, turn)?;
        let body = &pinned.policy.data;
        let verified = recovery::Policy::verify(&pinned.policy, &pinned.receipts, &body.members, body.creator, body.roster)?;
        let package = group::digest(b"kg/room-recovery/key-package/v1", &stage.key_package);
        let checked = verified.check_creator_successor(&stage.intent, &stage.successor, record.head, body.roster, package)?;
        checked.check_holder_stage(&stage.stage)?;
        Ok((record, stage, checked, wall))
    }

    pub(super) fn holder_renewal_display(&mut self, scope: db::RecoveryScope, generation: u64, turn: &StreamTurn)
    -> Result<Option<(Id, u64)>> {
        let (record, stage, _, wall) = self.holder_renewal_inputs(scope, generation, turn)?;
        let previous = self.repository.room_holder_choice(record.id())?;
        if wall < previous.as_ref().map_or(stage.expires, |choice| choice.data.expires) { return Ok(None); }
        let expected = previous.as_ref().map_or(0, |choice| choice.data.revision);
        let displayed = group::digest(b"kg/room-recovery/display-holder-renewal/v1", &group::encode(
            &(stage.envelope().display()?, expected, stage.expires), group::MAX_CONTROL,
        )?);
        Ok(Some((displayed, expected)))
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_holder_stage_renewal(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id,
    ) -> Result<()> {
        let turn = StreamTurn::bounded();
        let (known, expected) = self.holder_renewal_display(scope, generation, &turn.0)?
            .context("Срок согласия хранителя ещё действует")?;
        ensure!(known == displayed, "Подготовленная смена изменилась");
        let (record, stage, checked, wall) = self.holder_renewal_inputs(scope, generation, &turn.0)?;
        let revision = expected.checked_add(1).context("Версии согласия хранителя исчерпаны")?;
        let choice = checked.sign_room_stage_choice(&stage.stage, recovery::Side::Holder, revision, wall,
            &self.group_signer(record.id())?)?;
        let expires = choice.data.expires;
        self.commit_room_recovery_work(action, wall, expires,
            db::AccountOperation::SaveRoomHolderStageChoice(Box::new(db::groups::SaveHolderStageChoice {
                scope, settings_generation: generation, wall, expected, choice,
            })), &turn.0)
    }

    pub(in crate::ordered_dialog::runtime2) fn observe_room_stage_renewal(
        &mut self, hello: &recovery::CreatorReadHello, known: &CandidateAuthority,
        envelope: recovery::CreatorStageEnvelope, holder: Signed<recovery::RoomStageChoice>, turn: &StreamTurn,
    ) -> Result<()> {
        self.current_room_creator_read(hello, known, turn)?;
        ensure!(known.side == recovery::Side::Other);
        let room = known.selected.room;
        let wall = now()?;
        let (_, _, checked, _) = self.checked_candidate_welcome(known.scope, known.settings_generation, &envelope, wall)?;
        checked.check_room_stage_choice(&envelope.holder_stage, &holder)?;
        ensure!(holder.data.side == recovery::Side::Holder && (holder.data.issued..holder.data.expires).contains(&wall));
        if self.repository.observed_room_candidate_stage(room)?.as_ref() != Some(&envelope) {
            self.commit_room_recovery_work(shared_admin::random()?, wall, holder.data.expires,
                db::AccountOperation::SaveRoomObservedStage(Box::new(db::groups::SaveObservedCandidateStage {
                    scope: known.scope, settings_generation: known.settings_generation, wall, envelope,
                })), turn)?;
        }
        if self.repository.room_candidate_renewal(room)?.is_some_and(|known| known.holder == holder) { return Ok(()); }
        self.commit_room_recovery_work(shared_admin::random()?, wall, holder.data.expires,
            db::AccountOperation::SaveRoomCandidateRenewal(Box::new(db::groups::SaveCandidateRenewal {
                scope: known.scope, settings_generation: known.settings_generation, wall,
                action: db::groups::CandidateRenewalAction::Observe(holder),
            })), turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_candidate_stage_renewal(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id,
    ) -> Result<()> {
        let db::RecoveryScope::Room { room, .. } = scope else { anyhow::bail!("Выбрана другая комната"); };
        let earlier = self.repository.room_candidate_renewal(room)?.context("Продление хранителя недоступно")?;
        let stage = self.repository.observed_room_candidate_stage(room)?.context("Точная смена устройства недоступна")?;
        ensure!(earlier.display()? == displayed, "Согласие хранителя изменилось");
        let wall = now()?;
        let (proposal, _, checked, _) = self.checked_candidate_welcome(scope, generation, &stage, wall)?;
        if let Some(known) = earlier.own {
            checked.room_stage_consent(&stage.holder_stage, [&earlier.holder, &known], wall)?;
            return Ok(());
        }
        let signer = proposal.keys.scoped_keys().signing();
        let own = checked.sign_room_stage_choice(&stage.holder_stage, recovery::Side::Other,
            earlier.holder.data.revision, wall, &signer)?;
        let expires = checked.room_stage_consent(&stage.holder_stage, [&earlier.holder, &own], wall)?;
        let approved = stage.display()?;
        let confirmed = checked.sign_stage(&signer, stage.holder_stage.data.clone(), false)?;
        let confirmation = db::groups::SaveCandidateConfirmation {
            scope, settings_generation: generation, wall, approved,
            value: db::groups::CandidateConfirmation { material: stage.material,
                holder_stage: stage.holder_stage, confirmed },
        };
        let turn = StreamTurn::bounded();
        self.commit_room_recovery_work(action, wall, expires,
            db::AccountOperation::SaveRoomCandidateRenewal(Box::new(db::groups::SaveCandidateRenewal {
                scope, settings_generation: generation, wall,
                action: db::groups::CandidateRenewalAction::Approve { displayed, own, confirmation: Box::new(confirmation) },
            })), &turn.0)
    }

    pub(in crate::ordered_dialog::runtime2) fn room_renewal_for_rendezvous(
        &mut self, scope: db::RecoveryScope, generation: u64,
    ) -> Result<Option<recovery::CreatorRenewalVote>> {
        let db::RecoveryScope::Room { room, .. } = scope else { anyhow::bail!("Выбрана другая комната"); };
        let Some(known) = self.repository.room_candidate_renewal(room)? else { return Ok(None); };
        let Some(own) = known.own else { return Ok(None); };
        let stage = self.repository.observed_room_candidate_stage(room)?.context("Подтверждённая подготовка недоступна")?;
        let now = now()?;
        let (_, prepared, _) = self.current_restored_room_preparation(scope, generation, now)?;
        let proposal = self.repository.room_candidate_proposal(scope)?.context("Намерение восстановления недоступно")?;
        let pinned = prepared.policy();
        let old = &pinned.data;
        let policy = recovery::Policy::verify(pinned, prepared.receipts(), &old.members, old.creator, old.roster)?;
        let package = group::digest(b"kg/room-recovery/key-package/v1", &proposal.keys.package);
        let checked = stage.checked(&policy, &proposal.selected.intent, &proposal.keys.leaf, package)?;
        if checked.room_stage_consent(&stage.holder_stage, [&known.holder, &own], now).is_err() { return Ok(None); }
        let confirmed = self.repository.room_candidate_confirmation(room)?.context("Подтверждение создателя не сохранено")?;
        ensure!(confirmed.holder_stage == stage.holder_stage && confirmed.material == stage.material);
        Ok(Some(recovery::CreatorRenewalVote { choices: [known.holder, own], confirmed: confirmed.confirmed }))
    }

    pub(in crate::ordered_dialog::runtime2) fn accept_room_renewal_vote(
        &mut self, hello: &recovery::CreatorReadHello, known: &CandidateAuthority, vote: recovery::CreatorRenewalVote,
        turn: &StreamTurn,
    ) -> Result<bool> {
        self.current_room_creator_read(hello, known, turn)?;
        ensure!(known.side == recovery::Side::Holder);
        let room = known.selected.room;
        if self.repository.room_recovery_commit_record(room, known.selected.request)?.is_some() { return Ok(true); }
        let (_, stage, checked, wall) = self.holder_renewal_inputs(known.scope, known.settings_generation, turn)?;
        ensure!(stage.intent.data.request == known.selected.request && stage.stage.data.intent == hello.intent);
        let value = db::groups::ReadyHolderCommit {
            scope: known.scope, settings_generation: known.settings_generation, request: known.selected.request,
            displayed: stage.stage.data.intent, candidate: vote.confirmed, renewed: Some(vote.choices),
        };
        let expires = value.authorization_until(&stage, &checked, wall)?;
        if self.repository.ready_room_holder_commit(room)?.is_some_and(|saved| {
            saved.settings_generation == value.settings_generation && saved.request == value.request
                && saved.candidate == value.candidate && saved.renewed == value.renewed
        }) { return Ok(true); }
        self.commit_room_recovery_work(shared_admin::random()?, wall, expires,
            db::AccountOperation::SaveRoomHolderConfirmation(Box::new(db::groups::SaveHolderConfirmation { wall, value })), turn)?;
        Ok(true)
    }
}
