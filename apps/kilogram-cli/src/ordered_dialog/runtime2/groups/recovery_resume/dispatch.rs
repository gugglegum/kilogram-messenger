//! Reconcile the durable state machine on the exact prepared routes. Each
//! turn carries a single authenticated intent or readback.
use super::*;
use crate::ordered_dialog::runtime2::room_resume_stream::{Request, Response};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn outgoing_room_resume(
        &mut self, scope: db::RecoveryScope, generation: u64, for_creator: bool,
    ) -> Result<Option<(recovery::ResumeHello, Request)>> {
        let wall = now()?;
        let turn = StreamTurn::bounded();
        let context = self.resume_context(scope, generation, wall, &turn.0)?;
        let room = context.record.id();
        let prior = &context.prior.policy.data;
        if for_creator {
            ensure!(context.own == prior.holder);
            let Some(broker) = self.repository.reader_resume_broker(room)? else { return Ok(None); };
            let (action, selected, sent) = self.next_resume_broker_request(&context, &broker, wall)?;
            let peer = recovery::CutPeer::Creator { room, decision: context.decision, holder: prior.holder,
                creator: context.cutover.proof.leaf().data.id, challenge: crate::ordered_dialog::runtime2::recovery_readout::challenge()?,
            };
            return Ok(Some((recovery::ResumeHello { peer, turn: action, selected }, Request::Broker(sent))));
        }
        ensure!(context.own != prior.holder && context.own != prior.creator);
        if self.repository.resumed_reader_boundary(room)?.is_some() { return Ok(None); }
        let peer = recovery::CutPeer::Reader(self.room_reader_hello(scope, generation)?);
        let (action, selected, sent) = if let Some(candidate) = self.repository.reader_resume_candidate(scope)? {
            if let Some(stage) = self.repository.reader_resume_stage_state(scope)? {
                if let Some(signed) = stage.confirmation.filter(|value| wall < value.data.expires) {
                    (recovery::ResumeTurn::Confirm, signed.data.selection()?, recovery::ReaderResumeControl::Confirm(signed))
                } else {
                    let request = candidate.offer.request.data.request;
                    (recovery::ResumeTurn::Readback, recovery::resume_readback_selection(request)?, recovery::ReaderResumeControl::Readback(request))
                }
            } else {
                let offer = candidate.offer.clone();
                (recovery::ResumeTurn::Offer, offer.selection()?, recovery::ReaderResumeControl::Offer(Box::new(offer)))
            }
        } else {
            let selection = recovery::ResumeReaderPosition { reader: context.own, retained: context.record.head };
            (recovery::ResumeTurn::Checkpoint, selection.selection()?, recovery::ReaderResumeControl::Checkpoint(selection))
        };
        Ok(Some((recovery::ResumeHello { peer, turn: action, selected }, Request::Reader(sent))))
    }

    fn next_resume_broker_request(&self, context: &ResumeContext, broker: &db::groups::ReaderResumeBroker, wall: u64)
    -> Result<(recovery::ResumeTurn, Id, recovery::ResumeBrokerControl)> {
        use recovery::{ResumeBrokerControl as Control, ResumeTurn as Turn};
        if let Some(expired) = broker.stage.as_ref().filter(|stage| wall >= stage.publisher_stage.data.expires) {
            let request = expired.offer.request.data.request;
            return Ok((Turn::Readback, recovery::resume_readback_selection(request)?, Control::Readback(request)));
        }
        if let (Some(holder), Some(reader), Some(stage)) = (&broker.holder_confirmation, &broker.reader_confirmation, &broker.stage) {
            return Ok((Turn::Confirm, holder.data.selection()?, Control::Confirm {
                request: stage.offer.request.data.request, holder: holder.clone(), reader: reader.clone(),
            }));
        }
        if let Some(known) = self.repository.observed_resume_offer_by_room(context.record.id())?
            && let Some(holder) = known.holder_vote
        {
            return Ok((Turn::Offer, known.offer.selection()?, Control::Offer {
                checkpoints: Box::new(known.checkpoints), offer: Box::new(known.offer), holder,
            }));
        }
        Ok((Turn::Checkpoint, broker.position.selection()?, Control::Checkpoint(broker.position.clone())))
    }

    pub(in crate::ordered_dialog::runtime2) fn handle_room_resume(
        &mut self, hello: &recovery::ResumeHello, known: &RoomResumeAuthority, claim: recovery::SessionProof,
        proof: &Signed<recovery::SessionProof>, request: Request, turn: &StreamTurn,
    ) -> Result<(Response, Arc<AtomicBool>)> {
        self.verify_room_resume(hello, known, claim, proof, turn)?;
        request.check(hello)?;
        ensure!(known.side == recovery::Side::Holder);
        let context = self.resume_context(known.scope, known.generation, now()?, turn)?;
        let result = match (&hello.peer, request) {
            (recovery::CutPeer::Reader(selected), Request::Reader(request)) => {
                Response::Reader(self.handle_resume_reader(selected, known, &context, request, turn)?)
            }
            (recovery::CutPeer::Creator { .. }, Request::Broker(request)) if !known.terminal_only => {
                Response::Broker(self.handle_resume_broker(known, &context, request, turn)?)
            }
            _ => anyhow::bail!("Действие относится к другому маршруту восстановления"),
        };
        self.current_room_resume(hello, known, turn)?;
        Ok((result, self.room_resume_permit(known.scope)))
    }

    fn handle_resume_reader(&mut self, selected: &recovery::ReaderHello, known: &RoomResumeAuthority,
        context: &ResumeContext, received: recovery::ReaderResumeControl, turn: &StreamTurn) -> Result<recovery::ResumeReaderReadback> {
        use recovery::{ReaderResumeControl as Input, ResumeReaderReadback as Output};
        let room = context.record.id();
        if let Some(terminal) = self.repository.room_resume_holder_receipt(room, selected.reader)? {
            let exact = match &received {
                Input::Readback(request) => *request == terminal.envelope.offer.request.data.request,
                Input::Confirm(signed) => signed == &terminal.receipt.confirmations[2],
                _ => false,
            };
            ensure!(exact, "История относится к другому завершённому переходу");
            return Ok(Output::Committed(Box::new(terminal.receipt.clone())));
        }
        ensure!(!known.terminal_only && context.own == selected.holder);
        let wall = now()?;
        match received {
            Input::Checkpoint(position) => {
                ensure!(position.reader == selected.reader && position.retained == selected.retained);
                if position.retained.epoch >= self.reader_resume_replay_floor(context)?.epoch { return Ok(Output::Waiting); }
                if let Some(broker) = self.repository.reader_resume_broker(room)? {
                    ensure!(broker.position == position, "Ожидается сверка другого читателя");
                    return Ok(broker.checkpoints.map_or(Output::Waiting, |value| Output::Checkpoints(Box::new(value))));
                }
                self.store_resume_broker(context, known, db::groups::ReaderResumeBrokerEffect::ObservePosition(position), wall, turn)?;
                Ok(Output::Waiting)
            }
            Input::Offer(offer) => {
                let exact = self.repository.reader_resume_broker(room)?.context("Позиция читателя не подтверждена")?;
                ensure!(exact.position.reader == selected.reader && exact.position.retained == selected.retained
                    && offer.request.data.old_reader == selected.reader && offer.request.data.recorded_head == selected.retained);
                let checkpoints = exact.checkpoints.context("Текущая позиция канала ещё не подтверждена")?;
                if let Some(previous) = self.repository.observed_resume_offer_by_room(room)? {
                    ensure!(previous.offer == *offer && previous.checkpoints == checkpoints, "Прежний запрос читателя требует сверки");
                } else {
                    self.save_observed_room_resume_offer(context, known, db::groups::ObservedResumeOffer {
                        checkpoints, offer: *offer, holder_vote: None,
                    }, wall, turn)?;
                }
                Ok(exact.stage.map_or(Output::Waiting, Output::Stage))
            }
            Input::Confirm(signed) => {
                let state = self.repository.reader_resume_broker(room)?.context("Подготовленное участие недоступно")?;
                ensure!(state.position.reader == selected.reader && state.position.retained == selected.retained);
                if state.reader_confirmation.as_ref() != Some(&signed) {
                    self.store_resume_broker(context, known, db::groups::ReaderResumeBrokerEffect::SaveReaderConfirmation(signed), wall, turn)?;
                }
                Ok(Output::Waiting)
            }
            Input::Readback(request) => {
                let state = self.repository.reader_resume_broker(room)?.context("Подготовленное участие недоступно")?;
                ensure!(state.position.reader == selected.reader && state.position.retained == selected.retained);
                let Some(stage) = state.stage else { return Ok(Output::Waiting); };
                ensure!(stage.offer.request.data.request == request, "Проверяется другой запрос читателя");
                Ok(Output::Stage(stage))
            }
        }
    }

    fn handle_resume_broker(&mut self, known: &RoomResumeAuthority, context: &ResumeContext,
        received: recovery::ResumeBrokerControl, turn: &StreamTurn) -> Result<recovery::ResumeBrokerReadback> {
        use recovery::{ResumeBrokerControl as Input, ResumeBrokerReadback as Output};
        let room = context.record.id();
        ensure!(context.own == context.cutover.proof.leaf().data.id);
        let wall = now()?;
        match received {
            Input::Checkpoint(position) => {
                if position.retained.epoch >= self.reader_resume_replay_floor(context)?.epoch { return Ok(Output::Waiting); }
                let exact = self.sign_current_room_resume_checkpoint(known.scope, known.generation, position.reader,
                    recovery::ResumeRoomRole::Publisher, None, turn)?;
                Ok(Output::Checkpoint(Box::new(exact)))
            }
            Input::Offer { offer, checkpoints, holder } => {
                if let Some(stage) = self.repository.room_publisher_resume_stage(known.scope)? {
                    ensure!(stage.envelope.offer == *offer && stage.envelope.checkpoints == *checkpoints && stage.envelope.votes[1] == holder,
                        "Прежний переход читателя требует сверки");
                    return Ok(Output::Stage(Box::new(stage.envelope.clone())));
                }
                let observed = db::groups::ObservedResumeOffer { checkpoints: *checkpoints, offer: *offer, holder_vote: Some(holder) };
                if self.repository.observed_resume_offer_by_room(room)?.as_ref() != Some(&observed) {
                    self.save_observed_room_resume_offer(context, known, observed, wall, turn)?;
                }
                Ok(Output::Waiting)
            }
            Input::Confirm { request, holder, reader } => {
                let old_leaf = self.repository.resume_reader_for_stage(room, holder.data.intent)?.context("Показанная смена недоступна")?;
                if self.repository.committed_reader_at_publisher(room, old_leaf)?.is_some() {
                    let result = self.read_publisher_resume_receipt(known.scope, known.generation, old_leaf, request, turn)?;
                    ensure!(result.confirmations[1] == holder && result.confirmations[2] == reader, "Подтверждена другая смена читателя");
                    return Ok(Output::Committed(Box::new(result)));
                }
                let stage = self.repository.room_publisher_resume_stage(known.scope)?.context("Подготовка ещё не сохранена")?;
                ensure!(stage.envelope.offer.request.data.request == request);
                let displayed = stage.envelope.display()?;
                let result = self.commit_room_publisher_resume(known.scope, known.generation, displayed, [holder, reader], turn)?;
                Ok(Output::Committed(Box::new(result)))
            }
            Input::Readback(request) => {
                let Some(reader) = self.repository.resume_reader_for_request(room, request)? else {
                    return Ok(Output::Waiting);
                };
                if self.repository.committed_reader_at_publisher(room, reader)?.is_some() {
                    let result = self.read_publisher_resume_receipt(known.scope, known.generation, reader, request, turn)?;
                    return Ok(Output::Committed(Box::new(result)));
                }
                let stage = self.repository.room_publisher_resume_stage(known.scope)?.context("Подготовка ещё не сохранена")?;
                ensure!(stage.envelope.offer.request.data.request == request && stage.envelope.offer.request.data.old_reader == reader);
                if (stage.envelope.publisher_stage.data.offered..stage.envelope.publisher_stage.data.expires).contains(&wall) {
                    return Ok(Output::Stage(Box::new(stage.envelope.clone())));
                }
                Ok(Output::Waiting)
            }
        }
    }

    fn save_observed_room_resume_offer(&mut self, context: &ResumeContext, known: &RoomResumeAuthority,
        value: db::groups::ObservedResumeOffer, wall: u64, turn: &StreamTurn) -> Result<()> {
        let operation = db::AccountOperation::SaveObservedRoomResumeOffer(Box::new(db::groups::SaveObservedResumeOffer {
            scope: known.scope, settings_generation: known.generation, expected_revision: context.record.revision, wall, value,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?, operation, turn)
    }

    fn store_resume_broker(&mut self, context: &ResumeContext, known: &RoomResumeAuthority,
        effect: db::groups::ReaderResumeBrokerEffect, wall: u64, turn: &StreamTurn) -> Result<()> {
        let operation = db::AccountOperation::UpdateRoomResumeBroker(Box::new(db::groups::UpdateReaderResumeBroker {
            scope: known.scope, settings_generation: known.generation, expected_revision: context.record.revision, wall, effect,
        }));
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?, operation, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn accept_room_resume_readback(
        &mut self, hello: &recovery::ResumeHello, known: &RoomResumeAuthority, request: Request,
        answer: Response, turn: &StreamTurn,
    ) -> Result<()> {
        self.current_room_resume(hello, known, turn)?;
        request.check(hello)?;
        ensure!(known.side == recovery::Side::Other);
        let wall = now()?;
        let context = self.resume_context(known.scope, known.generation, wall, turn)?;
        let room = context.record.id();
        match (request, answer) {
            (Request::Reader(_), Response::Reader(recovery::ResumeReaderReadback::Waiting))
            | (Request::Broker(_), Response::Broker(recovery::ResumeBrokerReadback::Waiting)) => Ok(()),
            (Request::Reader(recovery::ReaderResumeControl::Checkpoint(position)),
             Response::Reader(recovery::ResumeReaderReadback::Checkpoints(checkpoints))) => {
                ensure!(position.retained == context.record.head && position.reader == context.own);
                self.resume_reader_display(&context, &checkpoints)?;
                if self.repository.observed_room_resume_checkpoints(room)?.as_ref() == Some(checkpoints.as_ref()) { return Ok(()); }
                let operation = db::AccountOperation::SaveObservedRoomResumeCheckpoints(Box::new(db::groups::SaveObservedResumeCheckpoints {
                    scope: known.scope, settings_generation: known.generation, expected_revision: context.record.revision, wall, checkpoints: *checkpoints,
                }));
                self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?, operation, turn)
            }
            (Request::Reader(_), Response::Reader(recovery::ResumeReaderReadback::Stage(envelope))) => {
                self.rehearse_reader_resume(known.scope, &context, &envelope)?;
                if self.repository.observed_reader_resume_stage(known.scope)?.as_ref() == Some(envelope.as_ref()) { return Ok(()); }
                let operation = db::AccountOperation::SaveObservedRoomResumeReaderStage(Box::new(db::groups::SaveObservedReaderResumeStage {
                    scope: known.scope, settings_generation: known.generation, expected_revision: context.record.revision, wall, envelope: *envelope,
                }));
                self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?, operation, turn)
            }
            (Request::Reader(_), Response::Reader(recovery::ResumeReaderReadback::Committed(terminal))) => {
                self.activate_resumed_reader_after_readback(known.scope, known.generation, *terminal, turn)
            }
            (Request::Broker(recovery::ResumeBrokerControl::Checkpoint(position)),
             Response::Broker(recovery::ResumeBrokerReadback::Checkpoint(selected))) => {
                ensure!(selected.data.reader == position.reader && position.retained.epoch < selected.data.replay_from.epoch);
                let signed = self.sign_current_room_resume_checkpoint(known.scope, known.generation, position.reader,
                    recovery::ResumeRoomRole::Holder, Some(&selected), turn)?;
                let checkpoints = [*selected, signed];
                if self.repository.reader_resume_broker(room)?.is_some_and(|broker| broker.checkpoints.as_ref() == Some(&checkpoints)) { return Ok(()); }
                self.store_resume_broker(&context, known, db::groups::ReaderResumeBrokerEffect::SaveCheckpoints(Box::new(checkpoints)), wall, turn)
            }
            (Request::Broker(_), Response::Broker(recovery::ResumeBrokerReadback::Stage(envelope))) => {
                self.rehearse_holder_resume(&context, &envelope)?;
                if self.repository.reader_resume_broker(room)?.is_some_and(|broker| broker.stage.as_ref() == Some(&envelope)) { return Ok(()); }
                self.store_resume_broker(&context, known, db::groups::ReaderResumeBrokerEffect::SaveStage(envelope), wall, turn)
            }
            (Request::Broker(_), Response::Broker(recovery::ResumeBrokerReadback::Committed(terminal))) => {
                self.activate_holder_after_resume_readback(known.scope, known.generation, *terminal, turn)
            }
            _ => anyhow::bail!("Ответ относится к другой фазе возвращения читателя"),
        }
    }
}
