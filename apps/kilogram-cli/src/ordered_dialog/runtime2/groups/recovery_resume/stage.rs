//! Stage the reader's exact Remove+Add in the effective publisher's detached
//! MLS provider. The saved result is available for readback after relocation.
use super::*;

impl Owner2 {
    pub(super) fn check_resume_current_participants(
        &mut self, current: &ResumeContext, checkpoints: &[Signed<recovery::ResumeCheckpoint>; 2],
        offer: &recovery::ResumeOffer, role: recovery::ResumeRoomRole,
    ) -> Result<recovery::CheckedResumeOffer> {
        let prior = &current.prior.policy.data;
        let publisher = current.cutover.proof.leaf().data.id;
        let own = match role { recovery::ResumeRoomRole::Publisher => publisher,
            recovery::ResumeRoomRole::Holder => prior.holder };
        let checkpoint = &checkpoints[0].data;
        let change = current.record.creator_history.transition_to(current.cutover.holder_stage.data.head)
            .context("Прежний переход издателя недоступен")?;
        ensure!(current.own == own && current.record.creator() == change.after
            && current.decision == checkpoint.prior_decision && current.decision == change.decision
            && current.record.head == checkpoint.parent && current.record.roster == checkpoint.roster
            && self.reader_resume_replay_floor(current)? == checkpoint.replay_from,
            "Полномочия, состав или окно канала изменились");
        Ok(current.policy.check_reader_resume_offer(&current.cutover, checkpoints.each_ref(), offer)?)
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_holder_resume_offer(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id, turn: &StreamTurn,
    ) -> Result<()> {
        let wall = now()?;
        let current = self.resume_context(scope, generation, wall, turn)?;
        let known = self.repository.observed_resume_offer(scope)?.context("Запрос читателя недоступен")?;
        ensure!(known.display()? == displayed, "Выбранный запрос читателя изменился");
        let checked = self.check_resume_current_participants(&current, &known.checkpoints, &known.offer,
            recovery::ResumeRoomRole::Holder)?;
        let vote = checked.sign_local_vote(recovery::ResumeRoomRole::Holder, &self.group_signer(current.record.id())?)?;
        let operation = db::AccountOperation::SaveRoomResumeHolderVote(Box::new(db::groups::SaveResumeHolderVote {
            scope, settings_generation: generation, expected_revision: current.record.revision, wall, displayed, vote,
        }));
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок проверки комнаты")?, operation, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn prepare_publisher_resume_stage(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id, turn: &StreamTurn,
    ) -> Result<()> {
        use crate::ordered_dialog::runtime2::groups_mls::Replacement;
        let wall = now()?;
        let current = self.resume_context(scope, generation, wall, turn)?;
        let name = current.record.id();
        let known = self.repository.observed_resume_offer(scope)?.context("Запрос читателя недоступен")?;
        let checked = self.check_resume_current_participants(&current, &known.checkpoints, &known.offer,
            recovery::ResumeRoomRole::Publisher)?;
        if let Some(saved) = self.repository.room_publisher_resume_stage(scope)? {
            ensure!(saved.envelope.offer == known.offer && saved.envelope.checkpoints == known.checkpoints,
                "Прежний переход читателя требует сверки");
            if wall < saved.envelope.publisher_stage.data.expires {
                ensure!(known.display()? == displayed || saved.envelope.display()? == displayed,
                    "Показанная смена места читателя изменилась");
                return Ok(());
            }
            ensure!(saved.envelope.display()? == displayed, "Выбранный срок подтверждения изменился");
            let mut envelope = saved.envelope.clone();
            let proof = envelope.checked(&current.policy, &current.cutover)?;
            let data = proof.create_stage(envelope.publisher_stage.data.head, &envelope.after, &envelope.commit, &envelope.welcome, wall)?;
            let expires = data.expires;
            envelope.publisher_stage = proof.sign_stage(data, recovery::ResumeStageRole::Publisher, wall, &self.group_signer(name)?)?;
            let sealed = db::groups::PublisherResumeStage::new(envelope, saved.predecessor, saved.provider())?;
            let renew = db::AccountOperation::SaveRoomResumePublisherStage(Box::new(db::groups::SaveResumePublisherStage {
                scope, settings_generation: generation, expected_revision: current.record.revision, wall, displayed, sealed,
            }));
            return self.commit_room_recovery_work(action, wall, expires, renew, turn);
        }
        ensure!(known.display()? == displayed, "Выбранный запрос читателя изменился");
        let publisher = current.record.local.as_ref().context("Действующий издатель недоступен")?;
        let holder_vote = known.holder_vote.as_ref().context("Хранитель ещё не подтвердил точный запрос")?;
        let signer = self.group_signer(name)?;
        let publisher_vote = checked.sign_local_vote(recovery::ResumeRoomRole::Publisher, &signer)?;
        let votes = [publisher_vote, holder_vote.clone(), known.offer.request.clone()];
        let authorized = checked.authorize(votes.each_ref())?;
        let next_reader = known.offer.successor.leaf();
        let previous_leaf = known.offer.request.data.old_reader;
        let after = group::Roster::new(current.record.roster.iter().map(|leaf| {
            if leaf.data.id == previous_leaf { next_reader.clone() } else { leaf.clone() }
        }).collect())?;
        let work = self.group_protect(name)?;
        let identity = self.scoped_room_for(&current.record)?.context("Состав канала недоступен")?;
        let opening = &current.prior.policy.data.opening.data;
        let survivors = after.iter().filter(|row| {
            row.data.peer != current.record.creator() && *row != next_reader && !opening.roster.contains(row)
        }).map(|row| identity.ordinary_surviving_proof(row.data.id).cloned())
            .collect::<Result<Vec<_>>>()?;
        let provider = self.repository.group_secrets(name)?.context("Состояние MLS недоступно")?;
        let predecessor = group::digest(b"kg/room-recovery/staged-provider/v1", &provider);
        let material = work.replace_leaf(&Replacement { parent: current.record.head, before: &current.record.roster,
            after: &after, holder: publisher, removed: previous_leaf, added: next_reader,
            added_package: known.offer.request.data.package,
        }, &known.offer.package)?;
        let data = authorized.create_stage(material.head, &after, &material.commit, &material.welcome, wall)?;
        let expires = data.expires;
        let stage = authorized.sign_stage(data, recovery::ResumeStageRole::Publisher, wall, &signer)?;
        let envelope = recovery::ResumeStageEnvelope { checkpoints: known.checkpoints.clone(), offer: known.offer.clone(),
            votes, publisher_stage: stage, after, commit: group::Limited::new(material.commit)?,
            welcome: group::Limited::new(material.welcome)?, survivors: group::Limited::new(survivors)?,
        };
        envelope.checked(&current.policy, &current.cutover)?;
        let sealed = db::groups::PublisherResumeStage::new(envelope, predecessor, work.storage_snapshot()?)?;
        let operation = db::AccountOperation::SaveRoomResumePublisherStage(Box::new(db::groups::SaveResumePublisherStage {
            scope, settings_generation: generation, expected_revision: current.record.revision, wall, displayed, sealed,
        }));
        self.commit_room_recovery_work(action, wall, expires, operation, turn)
    }

    pub(super) fn rehearse_reader_resume(
        &mut self, scope: db::RecoveryScope, context: &ResumeContext, envelope: &recovery::ResumeStageEnvelope,
    ) -> Result<(db::groups::ReaderResumeCandidate, recovery::AuthorizedResume, WorkingMls)> {
        let candidate = self.repository.reader_resume_candidate(scope)?.context("Подготовленное место читателя недоступно")?;
        ensure!(candidate.offer == envelope.offer && candidate.checkpoints == envelope.checkpoints,
            "Предлагается другая смена места читателя");
        let authorized = envelope.checked(&context.policy, &context.cutover)?;
        let workspace = WorkingMls::restore(context.record.id(), &candidate.provider())?;
        workspace.welcome(&envelope.welcome, context.cutover.proof.leaf().data.peer,
            envelope.offer.successor.leaf(), envelope.publisher_stage.data.head, &envelope.after)?;
        Ok((candidate, authorized, workspace))
    }

    pub(super) fn rehearse_holder_resume(&self, context: &ResumeContext, envelope: &recovery::ResumeStageEnvelope)
    -> Result<(recovery::AuthorizedResume, WorkingMls)> {
        use crate::ordered_dialog::runtime2::groups_mls::Replacement;
        let prior = &context.prior.policy.data;
        ensure!(context.own == prior.holder && context.record.head == envelope.checkpoints[0].data.parent
            && context.record.roster == envelope.checkpoints[0].data.roster,
            "Состав у хранителя изменился");
        let publisher = context.cutover.proof.leaf();
        ensure!(context.record.creator() == publisher.data.peer && context.record.roster.contains(publisher));
        let proof = envelope.checked(&context.policy, &context.cutover)?;
        let work = self.group_protect(context.record.id())?;
        let request = &envelope.offer.request.data;
        let args = Replacement { parent: context.record.head, before: &context.record.roster, after: &envelope.after,
            holder: publisher, removed: request.old_reader, added: envelope.offer.successor.leaf(), added_package: request.package,
        };
        work.advance_replacement(&args, envelope.publisher_stage.data.head, &envelope.commit)?;
        Ok((proof, work))
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_holder_resume_stage(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id, turn: &StreamTurn,
    ) -> Result<()> {
        let wall = now()?;
        let current = self.resume_context(scope, generation, wall, turn)?;
        let broker = self.repository.reader_resume_broker(current.record.id())?.context("Показанная смена читателя недоступна")?;
        let envelope = broker.stage.context("Показанная смена читателя недоступна")?;
        ensure!(displayed == envelope.display()?, "Точный показанный переход изменился");
        let (proof, _workspace) = self.rehearse_holder_resume(&current, &envelope)?;
        let stage = envelope.publisher_stage.data.clone();
        let expires = stage.expires;
        let confirmed = proof.sign_stage(stage, recovery::ResumeStageRole::Holder, wall, &self.group_signer(current.record.id())?)?;
        let work = db::AccountOperation::UpdateRoomResumeBroker(Box::new(db::groups::UpdateReaderResumeBroker {
            scope, settings_generation: generation, expected_revision: current.record.revision, wall,
            effect: db::groups::ReaderResumeBrokerEffect::SaveHolderConfirmation(confirmed),
        }));
        self.commit_room_recovery_work(action, wall, expires, work, turn)
    }

    pub(super) fn activate_holder_after_resume_readback(
        &mut self, scope: db::RecoveryScope, generation: u64, receipt: recovery::ResumeReceipt, turn: &StreamTurn,
    ) -> Result<()> {
        let wall = now()?;
        let current = self.resume_context(scope, generation, wall, turn)?;
        let room = current.record.id();
        let broker = self.repository.reader_resume_broker(room)?.context("Смена читателя недоступна")?;
        if let Some(known) = self.repository.room_resume_holder_receipt(room, broker.position.reader)? {
            ensure!(known.receipt == receipt, "Уже принят другой результат читателя");
            return Ok(());
        }
        let envelope = broker.stage.context("Ожидается исходная подготовка читателя")?;
        let (proof, work) = self.rehearse_holder_resume(&current, &envelope)?;
        let stage = &envelope.publisher_stage.data;
        let membership = proof.check_stage(stage, receipt.confirmations.each_ref())?;
        proof.check_committed(stage, membership, &receipt.committed)?;
        ensure!(broker.holder_confirmation.as_ref() == Some(&receipt.confirmations[1])
            && broker.reader_confirmation.as_ref() == Some(&receipt.confirmations[2]), "Подтверждена другая смена читателя");
        let certificate = recovery::ResumeCertificate {
            prior: current.cutover, replacement: envelope.offer.successor.clone(), checkpoints: envelope.checkpoints.clone(),
            request: envelope.offer.request.data.clone(), votes: envelope.votes.clone(), stage: stage.clone(), confirmations: receipt.confirmations.clone(),
        };
        let mut change = Change::edit(current.record.clone())?;
        let record = &mut change.apply.record;
        record.head = stage.head;
        record.roster = envelope.after.clone();
        record.frontier = Default::default();
        use crate::ordered_dialog::runtime2::scoped_rooms::{self, ResumedMember};
        let resumed = ResumedMember::from_durable(current.prior, certificate, record)?;
        let mut identity = self.scoped_room_for(&current.record)?.context("Контекстный состав канала недоступен")?;
        identity.install_resumed_reader(record, resumed)?;
        change.apply.secrets = SecretChange::Replace(scoped_rooms::combine(&identity, &work.storage_snapshot()?)?.to_vec());
        let mut channel_state = self.channel_state(&current.record)?;
        ensure!(channel_state.intents.is_empty(), "Сохраняется запрос старой эпохи");
        channel_state.membership = membership;
        channel_state.cursors.retain(|cursor| record.roster.iter().any(|row| row.data.id == cursor.reader_leaf));
        let channel = db::groups::ChannelApply { state: Some(channel_state),
            epochs: group::Limited::new(vec![db::groups::ChannelEpoch::new(stage.head)])?, ..Default::default() };
        let operation = db::AccountOperation::ApplyResumedReaderAtHolder(Box::new(db::groups::ApplyReaderResumeAtHolder {
            scope, settings_generation: generation, expected_revision: current.record.revision, wall,
            receipt, applied: Box::new(change.apply), channel: Box::new(channel),
        }));
        self.revoke_room_recovery_dispatches(room);
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?, operation, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_reader_resume_stage(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id, turn: &StreamTurn,
    ) -> Result<()> {
        let wall = now()?;
        let current = self.resume_context(scope, generation, wall, turn)?;
        let envelope = self.repository.observed_reader_resume_stage(scope)?.context("Показанная смена места недоступна")?;
        ensure!(displayed == envelope.display()?, "Точный показанный переход изменился");
        let (candidate, authorized, _workspace) = self.rehearse_reader_resume(scope, &current, &envelope)?;
        let stage = envelope.publisher_stage.data.clone();
        let expires = stage.expires;
        let signed = authorized.sign_stage(stage, recovery::ResumeStageRole::Reader, wall, &candidate.scoped_keys().signing())?;
        let operation = db::AccountOperation::SaveRoomResumeReaderVote(Box::new(db::groups::SaveResumeReaderVote {
            scope, settings_generation: generation, expected_revision: current.record.revision, wall, displayed, signed,
        }));
        self.commit_room_recovery_work(action, wall, expires, operation, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn commit_room_publisher_resume(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id,
        votes: [Signed<recovery::ResumeReaderStage>; 2], turn: &StreamTurn,
    ) -> Result<recovery::ResumeReceipt> {
        let wall = now()?;
        let context = self.resume_context(scope, generation, wall, turn)?;
        let room = context.record.id();
        let old_reader = self.repository.observed_resume_offer(scope)?.context("Запрос читателя недоступен")?.offer.request.data.old_reader;
        let staged = self.repository.room_publisher_resume_stage(scope)?.context("Выбранный переход ещё не подготовлен")?;
        let envelope = &staged.envelope;
        let stage = &envelope.publisher_stage.data;
        ensure!(displayed == envelope.display()? && (stage.offered..stage.expires).contains(&wall),
            "Срок показанного перехода истёк или переход изменился");
        ensure!(context.own == context.cutover.proof.leaf().data.id && context.record.head == envelope.checkpoints[0].data.parent
            && context.record.roster == envelope.checkpoints[0].data.roster && envelope.offer.request.data.old_reader == old_reader,
            "Действующий состав канала изменился");
        let confirmation = [envelope.publisher_stage.clone(), votes[0].clone(), votes[1].clone()];
        let authorized = envelope.checked(&context.policy, &context.cutover)?;
        let membership = authorized.check_stage(stage, confirmation.each_ref())?;
        let certificate = recovery::ResumeCertificate {
            prior: context.cutover.clone(), replacement: envelope.offer.successor.clone(),
            checkpoints: envelope.checkpoints.clone(), request: envelope.offer.request.data.clone(),
            votes: envelope.votes.clone(), stage: stage.clone(), confirmations: confirmation.clone(),
        };
        let mut change = Change::edit(context.record.clone())?;
        let record = &mut change.apply.record;
        record.head = stage.head;
        record.roster = envelope.after.clone();
        record.frontier = Default::default();
        use crate::ordered_dialog::runtime2::scoped_rooms::{self, ResumedMember};
        let resumed = ResumedMember::from_durable(context.prior.clone(), certificate, record)?;
        let mut identity = self.scoped_room_for(&context.record)?.context("Действующая контекстная комната недоступна")?;
        identity.install_resumed_reader(record, resumed)?;
        change.apply.secrets = SecretChange::Replace(scoped_rooms::combine(&identity, &staged.provider())?.to_vec());
        let mut channel_state = self.channel_state(&context.record)?;
        ensure!(channel_state.intents.is_empty(), "Сохраняется запрос старой эпохи");
        channel_state.membership = membership;
        channel_state.cursors.retain(|cursor| record.roster.iter().any(|row| row.data.id == cursor.reader_leaf));
        let channel = db::groups::ChannelApply { state: Some(channel_state),
            epochs: group::Limited::new(vec![db::groups::ChannelEpoch::new(stage.head)])?, ..Default::default() };
        let work = db::AccountOperation::CommitResumedReaderAtPublisher(Box::new(db::groups::CommitReaderResumeAtPublisher {
            scope, reader: old_reader, settings_generation: generation, expected_revision: context.record.revision, wall,
            displayed, confirmations: confirmation, applied: Box::new(change.apply), channel: Box::new(channel),
        }));
        self.revoke_room_recovery_dispatches(room);
        self.commit_room_recovery_work(shared_admin::random()?, wall, stage.expires, work, turn)?;
        self.read_publisher_resume_receipt(scope, generation, old_reader, envelope.offer.request.data.request, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn read_publisher_resume_receipt(
        &mut self, scope: db::RecoveryScope, generation: u64, reader: Id, request: group::RequestId, turn: &StreamTurn,
    ) -> Result<recovery::ResumeReceipt> {
        let context = self.resume_context(scope, generation, now()?, turn)?;
        let room = context.record.id();
        let known = self.repository.committed_reader_at_publisher(room, reader)?.context("Результат перехода ещё не сохранён")?;
        let stage = &known.envelope.publisher_stage.data;
        ensure!(context.own == context.cutover.proof.leaf().data.id && context.record.creator() == context.cutover.proof.leaf().data.peer
            && known.envelope.offer.request.data.request == request && known.envelope.offer.request.data.old_reader == reader
            && context.record.roster.contains(known.envelope.offer.successor.leaf()) && context.record.head.epoch >= stage.head.epoch,
            "Новый допуск читателя более не подтверждён");
        let authorized = known.envelope.checked(&context.policy, &context.cutover)?;
        let membership = authorized.check_stage(stage, known.confirmations.each_ref())?;
        ensure!(membership == known.membership, "Сохранён другой результат перехода");
        turn.check()?;
        let terminal = authorized.sign_committed(stage, membership, &self.group_signer(room)?)?;
        Ok(recovery::ResumeReceipt { confirmations: known.confirmations, committed: terminal })
    }

    pub(in crate::ordered_dialog::runtime2) fn activate_resumed_reader_after_readback(
        &mut self, scope: db::RecoveryScope, generation: u64,
        terminal: recovery::ResumeReceipt, turn: &StreamTurn,
    ) -> Result<()> {
        let db::RecoveryScope::Room { room, .. } = scope else { anyhow::bail!("Выбрана другая комната"); };
        let exact_receipt = group::digest(b"kg/room-recovery/exact-resume-receipt/v1", &group::encode(&terminal.committed, group::MAX_CONTROL)?);
        if let Some(known) = self.repository.resumed_reader_boundary(room)? {
            ensure!(known.request == terminal.committed.data.request && known.version == exact_receipt,
                "Уже принят другой результат возвращения читателя");
            return Ok(());
        }
        let wall = now()?;
        let context = self.resume_context(scope, generation, wall, turn)?;
        let stored = self.repository.reader_resume_stage_state(scope)?.context("Подтверждённое участие недоступно")?;
        let envelope = &stored.envelope;
        ensure!(stored.confirmation.as_ref() == Some(&terminal.confirmations[2])
            && envelope.publisher_stage == terminal.confirmations[0], "Издатель подтвердил другой переход");
        let (candidate, authorized, workspace) = self.rehearse_reader_resume(scope, &context, envelope)?;
        let stage = &envelope.publisher_stage.data;
        let membership = authorized.check_stage(stage, terminal.confirmations.each_ref())?;
        authorized.check_committed(stage, membership, &terminal.committed)?;

        let mut change = Change::edit(context.record.clone())?;
        let record = &mut change.apply.record;
        record.head = stage.head;
        record.roster = envelope.after.clone();
        record.local = Some(candidate.offer.successor.leaf().clone());
        record.frontier = Default::default();
        let publisher = context.cutover.proof.leaf().data.peer;
        let previous_switch = context.cutover.holder_stage.data.head;
        if let Some(known) = record.creator_history.transition_to(previous_switch) {
            ensure!(known.after == publisher && known.decision == context.decision && record.creator() == publisher);
        } else {
            record.record_prior_creator_replacement(&context.record, db::groups::CreatorReplacement {
                parent: context.cutover.intent.data.parent, child: previous_switch, before: context.record.creator(),
                after: publisher, decision: context.decision,
            })?;
        }
        let certificate = recovery::ResumeCertificate {
            prior: context.cutover.clone(), replacement: candidate.offer.successor.clone(),
            checkpoints: candidate.checkpoints.clone(), request: candidate.offer.request.data.clone(),
            votes: envelope.votes.clone(), stage: stage.clone(), confirmations: terminal.confirmations.clone(),
        };
        use crate::ordered_dialog::runtime2::scoped_rooms::{self, ConfirmedMember, LocalKeys, ResumedMember, RoomIdentity};
        let predecessor = ConfirmedMember::from_durable(context.prior.clone(), context.cutover.clone(), record)?;
        let opening = context.prior.policy.data.opening.clone();
        let resumed = ResumedMember::from_durable(context.prior, certificate, record)?;
        let keys = candidate.scoped_keys();
        let identity = RoomIdentity::resumed_reader(record, resumed, LocalKeys::new(&keys.signing(), &keys.authority_nonce()?),
            predecessor, &opening, envelope.survivors.to_vec())?;
        change.apply.secrets = SecretChange::Replace(scoped_rooms::combine(&identity, &workspace.storage_snapshot()?)?.to_vec());
        let old_channel = self.channel_state(&context.record)?;
        ensure!(old_channel.intents.is_empty(), "Сохраняется запрос старой эпохи");
        let channel = db::groups::ChannelApply {
            state: Some(db::groups::ChannelState { membership, cursors: Default::default(), intents: Default::default(), skipped: old_channel.skipped }),
            epochs: group::Limited::new(vec![db::groups::ChannelEpoch::new(stage.head)])?, ..Default::default()
        };
        let work = db::AccountOperation::ApplyResumedRoomReader(Box::new(db::groups::ApplyResumedReader {
            scope, settings_generation: generation, current_revision: context.record.revision, wall,
            replacement: candidate.offer.successor.clone(), cutover: context.cutover, checkpoints: candidate.checkpoints.clone(),
            selected: candidate.offer.request.data.clone(), votes: envelope.votes.clone(), resumed: stage.clone(),
            confirmations: terminal.confirmations, committed: terminal.committed, package: candidate.offer.package.clone(),
            commit: envelope.commit.clone(), welcome: envelope.welcome.clone(), group: Box::new(change.apply), channel: Box::new(channel),
        }));
        self.revoke_room_recovery_dispatches(room);
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок проверки комнаты")?, work, turn)
    }
}
