//! Owner turns for an exact, preconfirmed Legacy room conversion.
use super::*;
use super::super::super::recovery_readout::StreamTurn;
use crate::ordered_dialog::runtime2::groups_mls::{ConversionSeat, ConvertedSeat};
use db::groups::{ConversionTurn, LegacyConversionVote, LegacyRoomConversion, LocalConversionStage};
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

pub(in crate::ordered_dialog::runtime2) enum SelectedConversionTurn {
    Prepare { package: Vec<u8> },
    Receive { stage: Box<ConversionTurn> },
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2::groups) fn approve_legacy_conversion_plan(
        &mut self, room: Id, head: Head, plan: conversion::Plan, displayed: Id, action: Id,
    ) -> Result<()> {
        let current = self.group_record_exact(room, head)?;
        let local = current.local.as_ref().context("Действующее место недоступно")?;
        let seat = self.repository.legacy_room_local_seat(room)?.context("Новое место ещё не подготовлено")?;
        let wall = now()?;
        let generation = self.repository.recovery_settings()?.generation;
        ensure!(LegacyConversionVote::display(&seat.request, &plan, local.data.id, generation)? == displayed
            && self.group_self()? == local.data.peer, "Показанный состав комнаты изменился");
        if let Some(retained) = self.repository.legacy_conversion_vote(room)? {
            ensure!(retained.plan == plan && retained.parent_revision == current.revision
                && retained.generation == generation, "Уже подтверждено другое изменение участия");
            return Ok(());
        }
        let request = conversion::ConversionRequest::verify(&seat.request, current.opening()?, head, &current.roster)?;
        request.verify_plan(&plan)?;
        let checked = plan.check(current.opening()?, head, &current.roster)?;
        ensure!(plan.seats.iter().find(|row| row.old == local.data.id) == Some(&seat.offer.data.seat),
            "Новое место изменилось");
        let approval = conversion::Approval {
            old: checked.sign_old(local.data.id, &self.group_signer(room)?)?,
            scoped: checked.sign_scoped(local.data.id, &seat.keys().signing())?,
        };
        let vote = LegacyConversionVote { plan, approval, generation, parent_revision: current.revision };
        self.store_legacy_turn(wall, action, db::AccountOperation::StoreLegacyConversionVote(Box::new(
            db::groups::StoreLegacyConversionVote { displayed, wall, vote: Box::new(vote) },
        )))
    }

    #[cfg(test)]
    pub(in crate::ordered_dialog::runtime2::groups) fn start_legacy_conversion_stage(
        &mut self, room: Id, plan: conversion::Plan, approvals: group::Limited<conversion::Approval, { group::MEMBERS }>,
        prefix: Option<conversion::LegacyChannelConversionPrefix>, action: Id,
    ) -> Result<()> {
        self.start_legacy_conversion_stage_on(room, plan, approvals, prefix, action, &StreamTurn::bounded().0)
    }

    pub(super) fn start_legacy_conversion_stage_on(
        &mut self, room: Id, plan: conversion::Plan, approvals: group::Limited<conversion::Approval, { group::MEMBERS }>,
        prefix: Option<conversion::LegacyChannelConversionPrefix>, action: Id, permit: &StreamTurn,
    ) -> Result<()> {
        permit.check()?;
        let current = self.group_record_exact(room, plan.old_head)?;
        let local = current.local.as_ref().context("Действующее место недоступно")?;
        let vote = self.repository.legacy_conversion_vote(room)?.context("Состав ещё не подтверждён локально")?;
        ensure!(vote.plan == plan && vote.parent_revision == current.revision
            && self.group_self()? == local.data.peer, "Состав комнаты изменился");
        let checked = plan.check(current.opening()?, current.head, &current.roster)?;
        checked.check_approvals(&approvals)?;
        let wall = now()?;
        let provider = self.group_protect(room)?.snapshot()?;
        let turn = LegacyRoomConversion { plan, approvals, prefix, prepared: Default::default() };
        let next = LocalConversionStage::from_provider(vote.generation, current.revision, turn, local.data.id, provider)?;
        let work = db::groups::StoreLegacyConversion {
            room, wall, settings_generation: self.repository.recovery_settings()?.generation,
            expected: None, displayed: next.subject()?, pending: Box::new(next),
        };
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок решения изменился")?,
            db::AccountOperation::StoreLegacyConversion(Box::new(work)), permit)
    }

    /// One local provider transition. The caller supplies only an exact
    /// previously authenticated old-carrier message or the approved package.
    #[cfg(test)]
    pub(in crate::ordered_dialog::runtime2::groups) fn step_legacy_conversion(
        &mut self, room: Id, expected_stage: Id, selected: SelectedConversionTurn, action: Id,
    ) -> Result<ConversionTurn> {
        self.step_legacy_conversion_on(room, expected_stage, selected, action, &StreamTurn::bounded().0)
    }

    pub(super) fn step_legacy_conversion_on(
        &mut self, room: Id, expected_stage: Id, selected: SelectedConversionTurn, action: Id, permit: &StreamTurn,
    ) -> Result<ConversionTurn> {
        permit.check()?;
        let mut saved = self.repository.legacy_conversion_stage(room)?.context("Выбранный переход недоступен")?;
        let current = self.group_record_exact(room, saved.turn.plan.old_head)?;
        ensure!(saved.stamp()? == expected_stage && current.revision == saved.before_revision
            && current.local.as_ref().is_some_and(|own| self.group_self().is_ok_and(|peer| own.data.peer == peer)),
            "Подготовленный переход изменился");
        let seat = self.repository.legacy_room_local_seat(room)?.context("Новое место больше не подготовлено")?;
        let checked = saved.turn.plan.check(current.opening()?, current.head, &current.roster)?;
        let before = saved.turn.prepared.last().map_or(&current.roster, |row| &row.after);
        let parent = saved.turn.prepared.last().map_or(current.head, |row| row.stage.data.child);
        let index = saved.turn.prepared.len();
        let step = checked.seat_step(index, parent, before)?;
        let arguments = ConversionSeat { checked: &checked, approvals: &saved.turn.approvals, index, parent, before };
        let mut local_leaf = saved.local_leaf;
        let workspace;
        let result = match selected {
            SelectedConversionTurn::Prepare { package } => {
                ensure!(step.committer.data.id == local_leaf, "Право на следующий переход принадлежит другому участнику");
                workspace = WorkingMls::restore(room, &saved.provider())?;
                let signer = if local_leaf == seat.offer.data.seat.scoped.leaf().data.id {
                    seat.keys().signing()
                } else {
                    self.group_signer(room)?
                };
                let created = workspace.write_conversion_seat(arguments, &package, &signer)?;
                ConversionTurn { stage: created.stage, after: created.after, commit: group::Limited::new(created.commit)?,
                    welcome: created.welcome.map(group::Limited::new).transpose()? }
            }
            SelectedConversionTurn::Receive { stage } => {
                let evidence = ConvertedSeat { stage: stage.stage.clone(), after: stage.after.clone(),
                    commit: stage.commit.to_vec(), welcome: stage.welcome.as_ref().map(|bytes| bytes.to_vec()) };
                if step.removed == local_leaf {
                    let new = seat.offer.data.seat.scoped.leaf();
                    workspace = WorkingMls::restore(room, &seat.provider())?;
                    workspace.join_conversion_seat(arguments, &evidence, local_leaf, new)?;
                    local_leaf = new.data.id;
                } else {
                    workspace = WorkingMls::restore(room, &saved.provider())?;
                    workspace.apply_conversion_seat(arguments, &evidence)?;
                }
                *stage
            }
        };
        saved.local_leaf = local_leaf;
        saved.turn.prepared.push(result.clone())?;
        let next = saved.with_local_provider(workspace.snapshot()?)?;
        let wall = now()?;
        let work = db::groups::StoreLegacyConversion {
            room, wall, settings_generation: self.repository.recovery_settings()?.generation,
            expected: Some(expected_stage), displayed: next.subject()?, pending: Box::new(next),
        };
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок решения изменился")?,
            db::AccountOperation::StoreLegacyConversion(Box::new(work)), permit)?;
        Ok(result)
    }

    pub(in crate::ordered_dialog::runtime2::groups) fn legacy_conversion_installed(&mut self, room: Id) -> Result<Signed<conversion::Installed>> {
        let saved = self.repository.legacy_conversion_stage(room)?.context("Выбранный переход недоступен")?;
        let current = self.group_record_exact(room, saved.turn.plan.old_head)?;
        let local = current.local.as_ref().context("Действующее место недоступно")?;
        ensure!(current.revision == saved.before_revision && self.group_self()? == local.data.peer
            && saved.turn.prepared.len() == saved.turn.plan.seats.len(), "Переход ещё не записан локально");
        let seat = self.repository.legacy_room_local_seat(room)?.context("Выбранное новое место недоступно")?;
        ensure!(saved.local_leaf == seat.offer.data.seat.scoped.leaf().data.id, "Выбранное новое место изменилось");
        let checked = saved.turn.plan.check(current.opening()?, current.head, &current.roster)?;
        let final_turn = saved.turn.prepared.last().context("Переход ещё не записан локально")?;
        Ok(checked.sign_installed(local.data.id, final_turn.stage.data.child, &final_turn.after, &seat.keys().signing())?)
    }

    pub(super) fn store_legacy_turn(&mut self, wall: u64, action: Id, operation: db::AccountOperation) -> Result<()> {
        let turn = super::super::recovery_readout::StreamTurn::bounded();
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок решения изменился")?, operation, &turn.0)
    }
}
