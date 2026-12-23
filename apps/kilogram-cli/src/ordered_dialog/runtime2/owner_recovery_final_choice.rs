//! Final confirmation after both signed archive commitments. No final
//! choice is produced by observing a proposal or by replaying the rehearsal.
use super::*;
use kilogram_protocol::recovery_direct_v1::{CheckedIntent, Consent, FinalChoicesRetained, Subject};

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub(in crate::ordered_dialog::runtime2) struct FinalChoice {
    consent: Signed<Consent>,
    selection: Option<Signed<Subject>>,
}

fn choices(archive: &NativeArchive, role: Role) -> Option<(&Signed<Subject>, [&Signed<Consent>; 2])> {
    let local = archive.final_local.as_ref()?;
    let peer = archive.final_peer.as_ref()?;
    let (a, b) = if role == Role::Coordinator { (local, peer) } else { (peer, local) };
    Some((a.selection.as_ref()?, [&a.consent, &b.consent]))
}

fn displayed_final(intent: &CheckedIntent, role: Role, decision: u64) -> Result<Id> {
    displayed_subject(intent.subject(role), decision)
}

fn displayed_subject(subject: Subject, decision: u64) -> Result<Id> {
    ensure!(decision != 0, "Номер подтверждения недоступен");
    let subject = (subject, decision);
    Ok(groups_v1::digest(
        b"direct-recovery/1/local-final-review",
        &groups_v1::encode(&subject, 512)?,
    ))
}

fn displayed_refused_continuation(subject: Subject, refusal: Id, peer_commit: Id, decision: u64) -> Result<Id> {
    let subject = (subject, refusal, peer_commit, decision);
    Ok(groups_v1::digest(b"direct-recovery/1/local-resume-after-refusal", &groups_v1::encode(&subject, 512)?))
}

fn verify_final_choice(
    intent: &CheckedIntent,
    role: Role,
    choice: &FinalChoice,
    wall: u64,
) -> Result<()> {
    intent.verify_consent(&choice.consent, role, wall, 1)?;
    match (role, &choice.selection) {
        (Role::Coordinator, Some(selection)) => intent.verify_selection(selection)?,
        (Role::Partner, None) => {}
        _ => anyhow::bail!("Решение относится к другой роли"),
    }
    Ok(())
}

fn native_final_review<'a>(
    state: &'a NativeRoundState,
    current: &Current,
) -> Result<Option<(&'a NativeArchive, CheckedIntent)>> {
    let Some(archive) = &state.archive else { return Ok(None); };
    let Some(intent) = &archive.intent else { return Ok(None); };
    let checked = intent.clone().check(&current.basis.review.prior, current.basis.grants.each_ref())?;
    Ok(Some((archive, checked)))
}

fn next_final_decision(archive: &NativeArchive, wall: u64) -> Result<Option<u64>> {
    match &archive.final_local {
        Some(known) if wall >= known.consent.data.expires => Ok(Some(
            known.consent.data.decision.checked_add(1).context("Версия подтверждения исчерпана")?,
        )),
        Some(_) => Ok(None),
        None => Ok(Some(1)),
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn outgoing_native_final_choice(
        &mut self,
        auth: &NativeAuthority,
        session: &Session,
        opening: &NativeOpening,
        turn: &StreamTurn,
    ) -> Result<Option<FinalChoice>> {
        let (current, _, state) = self.native_round_state(auth, session, opening, turn)?;
        let Some((archive, checked)) = native_final_review(&state, &current)? else {
            return Ok(None);
        };
        let Some(choice) = &archive.final_local else { return Ok(None); };
        if current.wall >= choice.consent.data.expires {
            return Ok(None);
        }
        ensure!(self.repository.direct_history_commitment(current.slot, &current.basis.review.prior, archive.salt)?
            == archive.own.data.bound, "Граница прежней истории изменилась");
        verify_final_choice(&checked, current.basis.role, choice, current.wall)?;
        Ok(Some(choice.clone()))
    }

    pub(in crate::ordered_dialog::runtime2) fn retain_native_final_choice(
        &mut self,
        auth: &NativeAuthority,
        session: &Session,
        opening: &NativeOpening,
        incoming: Option<FinalChoice>,
        turn: &StreamTurn,
    ) -> Result<Option<Signed<FinalChoicesRetained>>> {
        let (current, checkpoint, mut state) = self.native_round_state(auth, session, opening, turn)?;
        let Some((archive, checked)) = native_final_review(&state, &current)? else {
            return Ok(None);
        };
        let role = current.basis.role;
        ensure!(self.repository.direct_history_commitment(current.slot, &current.basis.review.prior, archive.salt)?
            == archive.own.data.bound, "Граница прежней истории изменилась");
        let archive = state.archive.as_mut().context("Решение недоступно")?;
        if let Some(incoming) = incoming {
            verify_final_choice(&checked, current.remote(), &incoming, current.wall)?;
            ensure!(archive.final_peer.as_ref().is_none_or(|old| {
                old == &incoming || old.consent.data.decision < incoming.consent.data.decision
            }), "Получена прежняя версия согласия");
            archive.final_peer = Some(incoming);
        }
        let retained = choices(archive, role)
            .filter(|(_, choices)| choices.iter().all(|choice| current.wall < choice.data.expires))
            .map(|(selection, choices)| {
                checked.choices_retained(role, &current.keys.signing(), selection, choices, current.wall)
            })
            .transpose()?;
        self.save_round_state(auth, &current, checkpoint, &state, turn)?;
        Ok(retained)
    }

    pub(in crate::ordered_dialog::runtime2) fn promote_native_final_choice(
        &mut self,
        auth: &NativeAuthority,
        session: &Session,
        opening: &NativeOpening,
        peer_retained: Signed<FinalChoicesRetained>,
        turn: &StreamTurn,
    ) -> Result<()> {
        #[cfg(test)]
        if self.recovery_hold_final_install { return Ok(()); }
        let (current, checkpoint, state) = self.native_round_state(auth, session, opening, turn)?;
        self.commit_native_final_stage(current, checkpoint, state, opening,
            auth.scope, auth.settings, db::DirectNativePeerEvidence::Retained(peer_retained), turn, || auth.check())
    }

    fn commit_native_final_stage(
        &mut self, current: Current, checkpoint: db::DirectNativeCheckpoint, state: NativeRoundState,
        opening: &NativeOpening, scope: db::RecoveryScope, settings_generation: u64,
        peer_evidence: db::DirectNativePeerEvidence, turn: &StreamTurn, check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let (archive, checked) = native_final_review(&state, &current)?.context("Решение недоступно")?;
        let role = current.basis.role;
        let (choice, consents) = choices(archive, role).context("Оба согласия ещё не сохранены")?;
        match &peer_evidence {
            db::DirectNativePeerEvidence::Retained(proof) => {
                checked.check_retained_choices(current.remote(), proof, choice, consents, current.wall)?;
            }
            db::DirectNativePeerEvidence::Prepared(proof) => checked.verify_prepared(proof, current.remote())?,
        }
        let selection = db::DirectRecoverySelection {
            slot: current.slot,
            intent: checked.intent().clone(),
            grants: [
                groups_v1::Limited::new(current.basis.grants[0].encode()?)?,
                groups_v1::Limited::new(current.basis.grants[1].encode()?)?,
            ],
            choice: choice.clone(),
            wall: current.wall,
        };
        let cutover = db::DirectRecoveryCutover::select(role, &selection.intent.prior, &selection)?;
        let (pair, specs) = recovery_native_pair(&current, opening, &state)?;
        let account = self.repository.account_profile()?;
        let (profile, _) = pair.recovery_native_basis(account.incarnation, account.claim, 0)?;
        let mut round = state.round.clone();
        let lanes = round.take_step(&profile, &pair, opening, &specs, &current.keys, state.round.last_peer.clone(), current.wall)?
            .context("Обе сохранённые линии недоступны")?;
        let peer = current.review.peer.as_ref().context("Направление собеседника ещё не сохранено")?;
        let own = &current.review.own;
        let directions = if role == Role::Coordinator { [&own.direction, &peer.direction] }
            else { [&peer.direction, &own.direction] };
        let stage = db::DirectRecoveryStage::prepare(
            &cutover, pair, lanes, current.keys.clone(), directions.map(Clone::clone), current.review.publisher(),
        )?;
        let limit = consents.iter().map(|consent| consent.data.expires).min().context("Срок согласия")?;
        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let generation = self.repository.generation();
        let wall = current.wall;
        let operation = db::AccountOperation::PromoteDirectNative(Box::new(db::PromoteDirectNative {
            scope,
            settings_generation,
            rehearsal: checkpoint.stamp()?,
            local_history_salt: archive.salt,
            archive: if role == Role::Coordinator { [archive.own.clone(), archive.peer.clone().context("Граница собеседника недоступна")?] }
                else { [archive.peer.clone().context("Граница собеседника недоступна")?, archive.own.clone()] },
            selection,
            consents: consents.map(Clone::clone),
            peer_evidence,
            stage,
            wall,
        }));
        let outcome = self.repository.account_commit(generation, shared_admin::random()?, operation, &mut || {
            if turn.check().is_err() || check().is_err()
                || stop.load(Ordering::Acquire)
                || now().map_or(true, |at| at < wall || at < clock.load(Ordering::Acquire) || at >= limit)
                || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
            {
                return Err(db::Error::PolicyRejected("Direct recovery promotion no longer current"));
            }
            Ok(())
        });
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        outcome?;
        self.catalogue_changes.send_replace(());
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn native_final_display(
        &self,
        scope: db::RecoveryScope,
        wall: u64,
    ) -> Result<Option<Id>> {
        let Some((current, _, state)) = self.available_native_final_choice(scope, wall)? else {
            return Ok(None);
        };
        let (archive, checked) = native_final_review(&state, &current)?.context("Решение недоступно")?;
        next_final_decision(archive, wall)?
            .map(|decision| displayed_final(&checked, current.basis.role, decision))
            .transpose()
    }

    fn available_native_final_choice(
        &self,
        scope: db::RecoveryScope,
        wall: u64,
    ) -> Result<Option<(Current, db::DirectNativeCheckpoint, NativeRoundState)>> {
        let db::RecoveryScope::Direct { slot, .. } = scope else {
            return Ok(None);
        };
        if self.repository.provisional_direct_cancellation(scope)?.is_some_and(|(_, _, peer)| peer.is_some()) {
            return Ok(None);
        }
        let Some(saved) = self.repository.direct_native_checkpoint(slot)? else {
            return Ok(None);
        };
        let Some(current_source) = self.repository.direct_recovery_proposal_source(scope, wall)? else {
            return Ok(None);
        };
        if current_source.review_basis()?.is_none() {
            return Ok(None);
        }
        let current = self.current_native_rehearsal(scope, wall)?;
        ensure!(saved.opening.review == current.basis.review.digest()?);
        let state = NativeRoundState::read(&saved)?;
        let Some((archive, _)) = native_final_review(&state, &current)? else {
            return Ok(None);
        };
        if self.repository.direct_history_commitment(slot, &current.basis.review.prior, archive.salt)?
            != archive.own.data.bound
        {
            return Ok(None);
        }
        Ok(Some((current, saved, state)))
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_native_final(
        &mut self,
        scope: db::RecoveryScope,
        expected_settings: u64,
        displayed: Id,
        action: Id,
    ) -> Result<()> {
        let wall = now()?;
        let (_, endpoint) = self.endpoint.as_ref().context("Устройство пока недоступно")?;
        ensure!(
            self.proposal_profile_current(*endpoint.id.as_bytes(), wall)? == expected_settings,
            "Разрешение восстановления этой связи изменилось"
        );
        if self.renew_exact_staged_final(scope, expected_settings, displayed, action, wall)?.is_some() { return Ok(()); }
        let (current, mut saved, mut state) = self.available_native_final_choice(scope, wall)?
            .context("Показанная смена устройства изменилась")?;
        let (archive, checked) = native_final_review(&state, &current)?.context("Решение недоступно")?;
        let role = current.basis.role;
        let decision = match next_final_decision(archive, wall)? {
            Some(decision) => decision,
            None => {
                let accepted = archive.final_local.as_ref().context("Решение недоступно")?;
                ensure!(displayed_final(&checked, role, accepted.consent.data.decision)? == displayed,
                    "Показанная смена устройства изменилась");
                verify_final_choice(&checked, role, accepted, wall)?;
                return Ok(());
            }
        };
        ensure!(displayed_final(&checked, role, decision)? == displayed,
            "Показанная смена устройства изменилась");
        let signer = current.keys.signing();
        let consent = checked.consent(&signer, role, decision, wall)?;
        let expiry = consent.data.expires.min(current.expires()?);
        let selection = if role == Role::Coordinator {
            Some(checked.select(&signer)?)
        } else {
            None
        };
        let expected = Some(saved.stamp()?);
        state.archive.as_mut().context("Решение недоступно")?.final_local =
            Some(FinalChoice { consent, selection });
        use zeroize::Zeroize;
        saved.round.zeroize();
        saved.round = postcard::to_allocvec(&state)?;
        if let Some(selected) = provisional_readout(&current, &state)? { saved.final_readout = Some(selected); }
        self.commit_native_checkpoint(
            action,
            db::SaveDirectNativeCheckpoint {
                scope, expected, settings_generation: expected_settings, wall, value: saved, empty_peer: None,
            },
            expiry,
            || Ok(()),
        )
    }
}

pub(super) fn provisional_readout(current: &Current, state: &NativeRoundState) -> Result<Option<db::DirectNativeFinalReadout>> {
    let Some((archive, checked)) = native_final_review(state, current)? else { return Ok(None); };
    let role = current.basis.role;
    let Some((choice, consents)) = choices(archive, role) else { return Ok(None); };
    if consents.iter().any(|entry| current.wall >= entry.data.expires) { return Ok(None); }
    let other_archive = archive.peer.clone().context("Граница собеседника недоступна")?;
    let archive_votes = if role == Role::Coordinator { [archive.own.clone(), other_archive] }
        else { [other_archive, archive.own.clone()] };
    Ok(Some(db::DirectNativeFinalReadout {
        selection: db::DirectRecoverySelection {
            slot: current.slot, intent: checked.intent().clone(), choice: choice.clone(),
            wall: consents[0].data.not_before.max(consents[1].data.not_before),
            grants: [groups_v1::Limited::new(current.basis.grants[0].encode()?)?,
                groups_v1::Limited::new(current.basis.grants[1].encode()?)?],
        },
        consents: consents.map(Clone::clone), archive: archive_votes, salt: archive.salt,
    }))
}

impl Owner2 {
    fn current_provisional_readout(
        &self,
        scope: db::RecoveryScope,
        endpoint: Id,
    ) -> Result<(Current, db::DirectNativeCheckpoint, NativeRoundState, u64)> {
        let db::RecoveryScope::Direct {
            slot,
            pair,
            generation,
        } = scope
        else {
            anyhow::bail!("Выбрана другая связь");
        };
        let wall = now()?;
        let settings = self.proposal_profile_current(endpoint, wall)?;
        ensure!(
            self.repository.direct_recovery_cutover(slot)?.is_none()
                && !hooks::load()?.authority_read_failure,
            "Подготовка ответа изменилась"
        );
        let current = self.current_native_rehearsal(scope, wall)?;
        let saved = self
            .repository
            .direct_native_checkpoint(slot)?
            .context("Решение ещё не сохранено")?;
        let projection = saved
            .final_readout
            .as_ref()
            .context("Два подтверждения ещё не сохранены")?;
        ensure!(
            projection.selection.slot == slot
                && projection.selection.intent.prior.pair == pair
                && projection.selection.intent.prior.generation == generation
                && saved.opening.review == current.basis.review.digest()?,
            "Решение относится к другой связи"
        );
        let state = NativeRoundState::read(&saved)?;
        let (archive, checked) =
            native_final_review(&state, &current)?.context("Решение недоступно")?;
        ensure!(
            &projection.selection.intent == checked.intent()
                && self.repository.direct_history_commitment(
                    slot,
                    &checked.intent().prior,
                    archive.salt
                )? == archive.own.data.bound,
            "Граница прежней истории изменилась"
        );
        Ok((current, saved, state, settings))
    }

    // Outcome proofs are read using the exact historical selection. Only a
    // subsequent promotion uses the freshly valid native rehearsal consent.
    fn provisional_outcome_selection(
        &self, scope: db::RecoveryScope, endpoint: Id, wall: u64,
    ) -> Result<(Id, Role, CheckedIntent, db::DirectRecoveryProposalSource, u64)> {
        let db::RecoveryScope::Direct { slot, .. } = scope else {
            anyhow::bail!("Выбрана другая связь");
        };
        let settings = self.proposal_profile_current(endpoint, wall)?;
        ensure!(!hooks::load()?.authority_read_failure, "Подготовка ответа изменилась");
        let source = self.repository.direct_recovery_proposal_source(scope, wall)?
            .context("Подготовка связи недоступна")?;
        let saved = self.repository.direct_native_checkpoint(slot)?.context("Решение ещё не сохранено")?;
        let projection = saved.final_readout.as_ref().context("Два подтверждения ещё не сохранены")?;
        let basis = source.review_basis()?.context("Собеседник ещё не подтверждён")?;
        let checked = projection.selection.intent.clone().check(&basis.review.prior, basis.grants.each_ref())?;
        checked.verify_selection(&projection.selection.choice)?;
        let (stamp, subject, _) = self.repository.provisional_direct_cancellation(scope)?
            .context("Подготовка ответа изменилась")?;
        ensure!(saved.stamp()? == stamp && checked.subject(basis.role) == subject, "Подготовка ответа изменилась");
        Ok((stamp, basis.role, checked, source, settings))
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_provisional_recovery_readout(
        &self,
        slot: u8,
        pair: Id,
        local: Session,
        peer: Subject,
    ) -> Result<(db::RecoveryScope, u64, Id, Signed<Session>)> {
        ensure!(
            local.action == kilogram_protocol::recovery_direct_v1::Action::ReadOutcome,
            "Требуется чтение прежней подготовки"
        );
        let saved = self
            .repository
            .direct_native_checkpoint(slot)?
            .context("Подготовка недоступна")?;
        let projection = saved
            .final_readout
            .as_ref()
            .context("Решение ещё не сохранено")?;
        let prior = &projection.selection.intent.prior;
        ensure!(prior.pair == pair, "Маршрут относится к другой переписке");
        let scope = db::RecoveryScope::Direct {
            slot,
            pair,
            generation: prior.generation,
        };
        let endpoint = local.endpoints[local.subject.role.index()];
        let (_, role, checked, source, settings) = self.provisional_outcome_selection(scope, endpoint, now()?)?;
        let peer_role = [Role::Coordinator, Role::Partner][1 - role.index()];
        let keys = source.retained_keys.or_else(|| source.outgoing.as_ref().map(db::LocalRecoveryProposal::keys))
            .context("Контекстный ключ недоступен")?;
        ensure!(
            local.subject == checked.subject(role)
                && peer == checked.subject(peer_role),
            "Собеседник подтвердил другую смену устройства"
        );
        Ok((
            scope,
            settings,
            endpoint,
            checked.session(&keys.signing(), local)?,
        ))
    }

    pub(in crate::ordered_dialog::runtime2) fn accept_provisional_recovery_readout(
        &mut self,
        scope: db::RecoveryScope,
        endpoint: Id,
        settings_generation: u64,
        expected: Session,
        reply: kilogram_protocol::recovery_direct_v1::ReadOutcomeReply,
        turn: &StreamTurn,
    ) -> Result<()> {
        use kilogram_protocol::recovery_direct_v1::Action;
        turn.check()?;
        let wall = now()?;
        let (stamp, role, checked, _, settings) = self.provisional_outcome_selection(scope, endpoint, wall)?;
        let peer_role = [Role::Coordinator, Role::Partner][1 - role.index()];
        ensure!(
            settings == settings_generation
                && expected.action == Action::ReadOutcome
                && expected.subject == checked.subject(peer_role)
                && expected.endpoints[role.index()] == endpoint
                && reply.receipt.is_none(),
            "Сохранённая подготовка относится к другому сеансу"
        );
        checked.check_readout_reply(&reply, &expected, None)?;
        if let Some(proof) = reply.refused {
            let (_, _, known) = self.repository.provisional_direct_cancellation(scope)?
                .context("Подготовка ответа изменилась")?;
            if known.as_ref() == Some(&proof) {
                return Ok(());
            }
            let work = db::AccountOperation::SaveObservedProvisionalRefusal(db::SaveObservedProvisionalRefusal {
                scope, settings_generation, wall,
                value: db::ObservedProvisionalRefusal { checkpoint: stamp, proof },
            });
            return self.finish_direct_refusal(scope, work, wall, shared_admin::random()?, Some(turn));
        }
        let (current, checkpoint, state, settings) = self.current_provisional_readout(scope, endpoint)?;
        ensure!(settings == settings_generation && checkpoint.stamp()? == stamp, "Согласие изменилось");
        let peer = reply
            .prepared
            .context("Собеседник ещё не сохранил подготовленный результат")?;
        let opening = checkpoint.opening.clone();
        self.commit_native_final_stage(
            current,
            checkpoint,
            state,
            &opening,
            scope,
            settings,
            db::DirectNativePeerEvidence::Prepared(peer),
            turn,
            || Ok(()),
        )
    }
}

impl Owner2 {
    fn current_staged_renewal(
        &self,
        scope: db::RecoveryScope,
        wall: u64,
    ) -> Result<Option<db::DirectRecoveryCutover>> {
        let db::RecoveryScope::Direct {
            slot,
            pair,
            generation,
        } = scope
        else {
            return Ok(None);
        };
        let Some(cutover) = self.repository.direct_recovery_cutover(slot)? else {
            return Ok(None);
        };
        if !matches!(
            cutover.phase(),
            db::DirectRecoveryPhase::Prepared | db::DirectRecoveryPhase::LocalCommitted | db::DirectRecoveryPhase::Aborting
        ) {
            return Ok(None);
        }
        let prior = &cutover.intent().prior;
        ensure!(
            prior.pair == pair && prior.generation == generation,
            "Решение относится к другой связи"
        );
        if wall < self.clock_high_water.load(Ordering::Acquire) {
            return Ok(None);
        }
        Ok(Some(cutover))
    }

    pub(in crate::ordered_dialog::runtime2) fn staged_final_display(
        &self,
        scope: db::RecoveryScope,
        wall: u64,
    ) -> Result<Option<Id>> {
        let Some(cutover) = self.current_staged_renewal(scope, wall)? else {
            return Ok(None);
        };
        let subject = cutover.local_subject()?;
        let displayed = if let Some((refusal, peer_commit, decision)) = cutover.next_refusal_continuation(wall)? {
            displayed_refused_continuation(subject, refusal, peer_commit, decision)?
        } else if let Some(decision) = cutover.next_local_consent(wall)? {
            displayed_subject(subject, decision)?
        } else { return Ok(None); };
        match self.repository.check_direct_recovery_readback(scope, wall) {
            Ok(()) => {}
            Err(db::Error::PolicyRejected(_) | db::Error::OwnerMismatch | db::Error::Conflict) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        Ok(Some(displayed))
    }

    fn renew_exact_staged_final(
        &mut self,
        scope: db::RecoveryScope,
        expected_settings: u64,
        displayed: Id,
        action: Id,
        wall: u64,
    ) -> Result<Option<()>> {
        let Some(cutover) = self.current_staged_renewal(scope, wall)? else {
            return Ok(None);
        };
        let role = cutover.local_role();
        let subject = cutover.local_subject()?;
        let resume = cutover.next_refusal_continuation(wall)?;
        let decision = resume.map(|(_, _, decision)| decision).or(cutover.next_local_consent(wall)?);
        let Some(decision) = decision else {
            let known = cutover.consent_for(role).context("Прежнее подтверждение недоступно")?;
            let ordinary = displayed_subject(subject, known.data.decision)? == displayed;
            let resumed = cutover.saved_refusal_continuation()
                .filter(|(_, _, decision)| *decision == known.data.decision)
                .map(|(refusal, peer_commit, decision)| displayed_refused_continuation(subject, refusal, peer_commit, decision))
                .transpose()? == Some(displayed);
            ensure!(ordinary || resumed, "Показанная смена устройства изменилась");
            return Ok(Some(()));
        };
        let expected = if let Some((refusal, peer_commit, decision)) = resume {
            displayed_refused_continuation(subject, refusal, peer_commit, decision)?
        } else { displayed_subject(subject, decision)? };
        ensure!(
            expected == displayed
                && !hooks::load()?.authority_read_failure,
            "Показанная смена устройства изменилась"
        );
        let stage = self.repository.direct_recovery_stage(cutover.slot())?
            .context("Прежняя подготовка недоступна")?;
        let signed = if resume.is_some() {
            stage.sign_refused_continuation(&cutover, decision, wall)?
        } else { stage.sign_continued_consent(&cutover, decision, wall)? };
        let limit = signed.data.expires;
        let vault = self.repository.generation();
        let stopping = self.stop.clone();
        let clock = self.clock_high_water.clone();
        ensure!(
            self.repository.recovery_settings()?.generation == expected_settings,
            "Разрешение восстановления этой связи изменилось"
        );
        let consent = db::DirectRecoveryConsent { slot: cutover.slot(), scope, signed, wall };
        let operation = if let Some((refusal, peer_commit, _)) = resume {
            db::AccountOperation::ResumeRefusedDirectConsent(db::ResumeRefusedDirectConsent {
                expected_settings, consent, refusal, peer_commit,
            })
        } else {
            db::AccountOperation::RenewStagedDirectRecovery(Box::new(db::RenewStagedDirectConsent {
                expected_settings, consent,
            }))
        };
        let result = self.repository.account_commit(
            vault,
            action,
            operation,
            &mut || {
                if stopping.load(Ordering::Acquire)
                    || now().map_or(true, |at| {
                        at < wall || at < clock.load(Ordering::Acquire) || at >= limit
                    })
                    || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
                {
                    return Err(db::Error::PolicyRejected(
                        "Direct recovery renewal no longer current",
                    ));
                }
                Ok(())
            },
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        result?;
        self.catalogue_changes.send_replace(());
        Ok(Some(()))
    }
}
