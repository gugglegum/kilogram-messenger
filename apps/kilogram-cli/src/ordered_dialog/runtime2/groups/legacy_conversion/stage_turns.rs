//! Advance the already approved detached provider through one exact step.
use super::super::*;
use super::super::super::recovery_readout::StreamTurn;
use super::{seat_transfer::Start, turns::SelectedConversionTurn};
use db::groups::{LegacyConversionChoices, LegacyConversionNotice, LocalConversionStage};

impl Owner2 {
    pub(super) fn note_legacy_local_vote(&mut self, current: &Record, turn: &StreamTurn) -> Result<()> {
        let room = current.id();
        let Some(mut choices) = self.repository.legacy_conversion_choices(room)? else { return Ok(()); };
        let Some(vote) = self.repository.legacy_conversion_vote(room)? else { return Ok(()); };
        let own = current.local.as_ref().context("Участие недоступно")?;
        ensure!(own.data.peer == current.creator() && choices.plan() == Some(&vote.plan));
        if !choices.has_approval(own.data.id) {
            let previous = choices.stamp()?;
            if choices.observe_approval(current.opening()?, current.head, &current.roster, own.data.peer, vote.approval)? {
                self.save_legacy_choices(room, Some(previous), choices, turn)?;
            }
        }
        Ok(())
    }

    pub(super) fn ready_legacy_conversion_start(
        &mut self, record: &Record, for_leaf: Id, choices: &LegacyConversionChoices,
    ) -> Result<Option<Start>> {
        let Some((plan, approvals)) = choices.fully_approved(record.opening()?, record.head, &record.roster)? else {
            return Ok(None);
        };
        let checked = plan.check(record.opening()?, record.head, &record.roster)?;
        let prefix = if record.kind()? == Kind::Channel {
            let Some(prefix) = choices.progress.complete_prefix(&checked, record.roster.len() - 1)? else {
                return Ok(None);
            };
            Some(prefix)
        } else {
            None
        };
        let first = checked.seat_step(0, record.head, &record.roster)?;
        let first_package = if for_leaf == first.committer.data.id {
            Some(choices.approved_package(first.removed)?.clone())
        } else {
            None
        };
        Ok(Some(Start {
            plan: plan.clone(), approvals: group::Limited::new(approvals.to_vec())?, prefix, first_package,
        }))
    }

    pub(super) fn accept_legacy_conversion_start(
        &mut self, record: &Record, start: Start, turn: &StreamTurn,
    ) -> Result<()> {
        let room = record.id();
        let own = record.local.as_ref().context("Участие недоступно")?;
        let checked = start.plan.check(record.opening()?, record.head, &record.roster)?;
        let first = checked.seat_step(0, record.head, &record.roster)?;
        let needs_package = first.committer.data.id == own.data.id;
        ensure!(start.first_package.is_some() == needs_package);
        if let Some(package) = &start.first_package {
            checked.check_package(first.removed, package)?;
        }
        if let Some(known) = self.repository.legacy_conversion_stage(room)? {
            ensure!(known.turn.plan == start.plan && known.turn.approvals == start.approvals
                && known.turn.prefix == start.prefix, "Уже подготовлен другой переход");
        } else {
            self.start_legacy_conversion_stage_on(room, start.plan, start.approvals, start.prefix,
                shared_admin::random()?, turn)?;
        }
        let saved = self.repository.legacy_conversion_stage(room)?.context("Подготовка комнаты недоступна")?;
        if let Some(package) = start.first_package && saved.turn.prepared.is_empty() {
            self.step_legacy_conversion_on(room, saved.stamp()?, SelectedConversionTurn::Prepare { package: package.to_vec() },
                shared_admin::random()?, turn)?;
        }
        Ok(())
    }

    pub(super) fn append_prepared_legacy_seat(
        &mut self, current: &Record, saved: &LocalConversionStage, stage: db::groups::ConversionTurn, turn: &StreamTurn,
    ) -> Result<()> {
        let index = usize::from(stage.stage.data.index);
        if let Some(known) = saved.turn.prepared.get(index) {
            ensure!(known.stage == stage.stage && known.commit == stage.commit && known.after == stage.after
                && known.welcome == stage.welcome, "Другой этап уже сохранён");
            return Ok(());
        }
        ensure!(index == saved.turn.prepared.len(), "Ожидается предыдущий этап");
        self.step_legacy_conversion_on(current.id(), saved.stamp()?, SelectedConversionTurn::Receive { stage: Box::new(stage) },
            shared_admin::random()?, turn)?;
        Ok(())
    }

    pub(super) fn advance_legacy_coordinator(
        &mut self, record: &Record, turn: &StreamTurn,
    ) -> Result<()> {
        let own = record.local.as_ref().context("Участие недоступно")?;
        ensure!(own.data.peer == record.creator());
        if self.repository.legacy_conversion_vote(record.id())?.is_none() {
            return Ok(());
        }
        self.note_legacy_local_vote(record, turn)?;
        let room = record.id();
        let Some(mut choices) = self.repository.legacy_conversion_choices(room)? else { return Ok(()); };
        let Some((plan, _)) = choices.fully_approved(record.opening()?, record.head, &record.roster)? else {
            return Ok(());
        };
        let plan = plan.clone();
        if record.kind()? == Kind::Channel && choices.progress.prefix().is_none() {
            let before = self.repository.channel_epoch(room, record.head)?;
            let vote = self.repository.legacy_conversion_vote(room)?.context("Нет согласия издателя")?;
            let selected = db::groups::LegacyConversionVote::display(choices.request(), &plan, own.data.id, vote.generation)?;
            let prefix = self.seal_legacy_conversion_prefix(room, selected)?;
            let previous = choices.stamp()?;
            let checked = plan.check(record.opening()?, record.head, &record.roster)?;
            if choices.progress.save_prefix(&checked, prefix, &before.positions)? {
                self.save_legacy_choices(room, Some(previous), choices, turn)?;
            }
            return Ok(());
        }
        let Some(stage) = self.repository.legacy_conversion_stage(room)? else {
            if let Some(start) = self.ready_legacy_conversion_start(record, own.data.id, &choices)? {
                self.accept_legacy_conversion_start(record, start, turn)?;
            }
            return Ok(());
        };
        let index = stage.turn.prepared.len();
        let checked = plan.check(record.opening()?, record.head, &record.roster)?;
        if index < plan.seats.len() {
            let head = stage.turn.prepared.last().map_or(record.head, |step| step.stage.data.child);
            let roster = stage.turn.prepared.last().map_or(&record.roster, |step| &step.after);
            let next = checked.seat_step(index, head, roster)?;
            if stage.local_leaf == next.committer.data.id {
                let package = choices.approved_package(next.removed)?.to_vec();
                self.step_legacy_conversion_on(room, stage.stamp()?, SelectedConversionTurn::Prepare { package },
                    shared_admin::random()?, turn)?;
            }
            return Ok(());
        }
        let final_turn = stage.turn.prepared.last().context("Переход ещё не сохранён")?;
        let head = final_turn.stage.data.child;
        let installed = self.legacy_conversion_installed(room)?;
        let previous = choices.stamp()?;
        if choices.progress.save_installed(&checked, own.data.id, head, &final_turn.after, installed)? {
            self.save_legacy_choices(room, Some(previous), choices.clone(), turn)?;
        }
        if let Some(receipts) = choices.progress.complete_installed(&plan, &checked, head, &final_turn.after)? {
            let stamp = stage.stamp()?;
            let anchor = self.sign_legacy_conversion_anchor(room, stamp)?;
            self.finish_legacy_conversion_on(room, stamp, receipts, anchor, shared_admin::random()?, turn)?;
        }
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2::groups) fn accept_legacy_conversion_notice(
        &mut self, record: &Record, notice: LegacyConversionNotice, turn: &StreamTurn,
    ) -> Result<()> {
        let room = record.id();
        if let Some(saved) = self.repository.legacy_conversion_readback(room)? {
            ensure!(saved.notice() == &notice, "Другой итог комнаты уже сохранён");
            return Ok(());
        }
        let stage = self.repository.legacy_conversion_stage(room)?.context("Подготовленный переход недоступен")?;
        let last = stage.turn.prepared.last().context("Локальный переход ещё не сохранён")?;
        ensure!(stage.turn.prepared.len() == stage.turn.plan.seats.len() && notice.request == stage.turn.plan.request
            && notice.parent == stage.turn.plan.old_head && notice.successor == last.stage.data.child
            && notice.anchor.data.head == notice.successor);
        ensure!(stage.decision_for(&record, &notice.receipts, &notice.anchor)? == notice.decision,
            "Получено другое решение комнаты");
        self.finish_legacy_conversion_on(room, stage.stamp()?, notice.receipts, notice.anchor,
            shared_admin::random()?, turn)
    }
}
