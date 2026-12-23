//! Pull one bounded conversion piece over the already admitted old carrier.
use super::super::*;
use super::{preparation::Preparation, seat_transfer::{self, Fragment, Receiving, Start, TransferId, TransferPurpose}};
use crate::ordered_dialog::runtime2::recovery_readout::StreamTurn;
use db::groups::{LegacyConversionNotice, LegacyConversionResult, LegacyConversionVote, LegacyLocalSeat};
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

impl Owner2 {
    fn legacy_transfer(
        &self, record: &Record, origin: &Signed<conversion::ConversionRequest>, recipient: Id, what: TransferPurpose,
    ) -> TransferId {
        TransferId { request: origin.data.request, room: record.id(), parent: origin.data.head, recipient, what }
    }

    fn pull_legacy_piece(&self, selected: TransferId, link: &Link2) -> Preparation {
        let index = self.legacy_conversion_receiving.as_ref()
            .and_then(|current| current.index(selected, link, std::time::Instant::now())).unwrap_or(0);
        Preparation::Pull { selected, index }
    }

    pub(super) fn legacy_transport_outgoing(
        &mut self, current: &Record, seat: &LegacyLocalSeat, target: Peer, link: &Link2, step: usize,
    ) -> Result<Option<Preparation>> {
        let room = current.id();
        let own = current.local.as_ref().context("Участие недоступно")?;
        let selected = |owner: &Owner2, what| owner.legacy_transfer(current, &seat.request, own.data.id, what);
        let saved = self.repository.legacy_conversion_stage(room)?;
        if own.data.peer == current.creator() {
            let permit = StreamTurn::for_link(link);
            self.advance_legacy_coordinator(current, &permit.0)?;
            // A committed mode boundary supersedes the pre-turn snapshot.
            if self.repository.legacy_conversion_readback(room)?.is_some() { return Ok(None); }
            if let Some(saved) = saved
                && saved.turn.prepared.is_empty()
                && current.roster.iter().any(|row| row.data.id == saved.turn.plan.holder && row.data.peer == target)
            {
                return Ok(Some(self.pull_legacy_piece(selected(self, TransferPurpose::Seat(0)), link)));
            }
            return Ok((step % 2 == 0).then(|| Preparation::Request(seat.request.clone())));
        }

        if let Some(saved) = saved {
            self.legacy_prefix_receipts.remove(&room);
            let index = saved.turn.prepared.len();
            if index == 0 && own.data.id == saved.turn.plan.holder {
                // Starting the detached stage and writing the first turn are
                // separate commits. Read the same approved package again if
                // this holder reopened between them.
                return Ok(Some(self.pull_legacy_piece(selected(self, TransferPurpose::Start), link)));
            }
            if index < saved.turn.plan.seats.len() {
                return Ok(Some(self.pull_legacy_piece(selected(self, TransferPurpose::Seat(u8::try_from(index)?)), link)));
            }
            return if step % 2 == 0 {
                Ok(Some(Preparation::Installed(self.legacy_conversion_installed(room)?)))
            } else {
                Ok(Some(self.pull_legacy_piece(selected(self, TransferPurpose::Final), link)))
            };
        }
        if let Some(vote) = self.repository.legacy_conversion_vote(room)? {
            return Ok(Some(match (current.kind()?, step % 3) {
                (_, 0) => Preparation::Approval(vote.approval),
                (Kind::Channel, 1) => {
                    let displayed = LegacyConversionVote::display(&seat.request, &vote.plan, own.data.id, vote.generation)?;
                    if let Some(receipt) = self.legacy_prefix_receipt(room, displayed)? {
                        Preparation::PrefixSeen(receipt)
                    } else {
                        self.pull_legacy_piece(selected(self, TransferPurpose::Prefix), link)
                    }
                }
                _ => self.pull_legacy_piece(selected(self, TransferPurpose::Start), link),
            }));
        }
        let observed = self.repository.observed_legacy_conversion(room)?;
        Ok(Some(if step % 2 == 0 || observed.is_none() {
            Preparation::Offer(seat.offer.clone())
        } else {
            self.pull_legacy_piece(selected(self, TransferPurpose::Plan), link)
        }))
    }

    pub(super) fn read_legacy_transport_piece(
        &mut self, record: &Record, request: &Signed<conversion::ConversionRequest>,
        peer: Peer, selected: TransferId, index: u8,
    ) -> Result<Option<Preparation>> {
        let actor = record.roster.iter().find(|row| row.data.peer == peer).context("Участник изменился")?;
        ensure!(selected == self.legacy_transfer(record, request, actor.data.id, selected.what));
        let own = record.local.as_ref().context("Участие недоступно")?;
        if own.data.peer != record.creator() {
            ensure!(actor.data.peer == record.creator() && selected.what == TransferPurpose::Seat(0));
            let Some(stage) = self.repository.legacy_conversion_stage(record.id())? else { return Ok(None); };
            ensure!(stage.turn.plan.holder == own.data.id);
            if stage.turn.prepared.is_empty() { return Ok(None); }
            let after = seat_transfer::selected_seat(record, &stage, 0, peer)?;
            return Ok(seat_transfer::part(selected, index, &after)?.map(Preparation::Piece));
        }
        let Some(choices) = self.repository.legacy_conversion_choices(record.id())? else { return Ok(None); };
        let reply = match selected.what {
            TransferPurpose::Plan => {
                let Some(plan) = choices.plan() else { return Ok(None); };
                seat_transfer::part(selected, index, plan)?
            }
            TransferPurpose::Prefix => {
                let Some(prefix) = choices.progress.prefix() else { return Ok(None); };
                seat_transfer::part(selected, index, prefix)?
            }
            TransferPurpose::Start => {
                let Some(start) = self.ready_legacy_conversion_start(record, actor.data.id, &choices)? else { return Ok(None); };
                seat_transfer::part(selected, index, &start)?
            }
            TransferPurpose::Seat(turn) => {
                let Some(stage) = self.repository.legacy_conversion_stage(record.id())? else { return Ok(None); };
                if usize::from(turn) >= stage.turn.prepared.len() { return Ok(None); }
                let after = seat_transfer::selected_seat(record, &stage, usize::from(turn), peer)?;
                seat_transfer::part(selected, index, &after)?
            }
            TransferPurpose::Final => return Ok(None),
        };
        Ok(reply.map(Preparation::Piece))
    }

    pub(super) fn legacy_finish_piece(
        &self, record: &Record, saved: &LegacyConversionResult, peer: Peer, selected: TransferId, index: u8,
    ) -> Result<Option<Preparation>> {
        let original = saved.roster().iter().find(|row| row.data.peer == peer).context("Прежнее участие недоступно")?;
        ensure!(selected == self.legacy_transfer(record, saved.request(), original.data.id, TransferPurpose::Final));
        ensure!(record.phase == Phase::Active && record.conflict.is_none() && record.closure.is_none());
        let checked = conversion::ConversionRequest::verify(saved.request(), record.opening()?, saved.parent(), saved.roster())?;
        let incarnation = checked.place(original.data.id)?.incarnation;
        // The signed result can finish this still authorized place. A later
        // exclusion or device change must not re-admit it through readback.
        let leaf = saved.notice().anchor.data.roster.iter().find(|entry| entry.data.id == incarnation)
            .context("Подтверждённое новое место недоступно")?;
        ensure!(record.roster.contains(leaf), "Разрешение этого места изменилось");
        Ok(seat_transfer::part(selected, index, saved.notice())?.map(Preparation::Piece))
    }

    pub(super) fn accept_legacy_transport_piece(
        &mut self, current: &Record, request: &Signed<conversion::ConversionRequest>, peer: Peer, link: &Link2,
        frame: Fragment, turn: &StreamTurn,
    ) -> Result<Option<Preparation>> {
        let own = current.local.as_ref().context("Участие недоступно")?;
        let stage = self.repository.legacy_conversion_stage(current.id())?;
        let what = frame.selected.what;
        let vote = self.repository.legacy_conversion_vote(current.id())?;
        let expected = self.legacy_transfer(current, request, own.data.id, what);
        ensure!(frame.selected == expected);
        if own.data.peer == current.creator() {
            ensure!(stage.as_ref().is_some_and(|stage| stage.turn.prepared.is_empty()
                && current.roster.iter().any(|row| row.data.id == stage.turn.plan.holder && row.data.peer == peer))
                && what == TransferPurpose::Seat(0));
        } else {
            ensure!(peer == current.creator());
            match what {
                TransferPurpose::Plan => ensure!(stage.is_none() && vote.is_none()
                    && self.repository.legacy_room_local_seat(current.id())?.is_some()),
                TransferPurpose::Prefix => ensure!(stage.is_none() && vote.is_some() && current.kind()? == Kind::Channel),
                TransferPurpose::Start => ensure!(vote.is_some()),
                TransferPurpose::Seat(index) => ensure!(stage.as_ref().is_some_and(|stage|
                    usize::from(index) == stage.turn.prepared.len() && usize::from(index) < stage.turn.plan.seats.len())),
                TransferPurpose::Final => ensure!(stage.as_ref().is_some_and(|stage| stage.turn.prepared.len() == stage.turn.plan.seats.len())),
            }
        }
        let Some(raw) = Receiving::receive(&mut self.legacy_conversion_receiving, expected, link, frame, std::time::Instant::now())? else {
            return Ok(None);
        };
        match what {
            TransferPurpose::Plan => {
                let plan: conversion::Plan = seat_transfer::decode(&raw)?;
                let mut known = self.repository.observed_legacy_conversion(current.id())?.context("Предложение комнаты недоступно")?;
                let previous = known.stamp()?;
                if let Some(existing) = &known.observed_plan {
                    ensure!(existing == &plan);
                } else {
                    known.observed_plan = Some(plan);
                    self.save_legacy_observation(current.id(), Some(previous), known, turn)?;
                }
            }
            TransferPurpose::Prefix => {
                let vote = vote.context("Нет согласия читателя")?;
                let displayed = db::groups::LegacyConversionVote::display(request, &vote.plan, own.data.id, vote.generation)?;
                let prefix = seat_transfer::decode(&raw)?;
                let receipt = self.confirm_legacy_conversion_prefix(current.id(), displayed, &prefix)?;
                return Ok(Some(Preparation::PrefixSeen(receipt)));
            }
            TransferPurpose::Start => {
                let start: Start = seat_transfer::decode(&raw)?;
                self.accept_legacy_conversion_start(current, start, turn)?;
            }
            TransferPurpose::Seat(_) => {
                self.append_prepared_legacy_seat(current, &stage.context("Подготовка комнаты недоступна")?,
                    seat_transfer::decode(&raw)?, turn)?;
            }
            TransferPurpose::Final => {
                let notice: LegacyConversionNotice = seat_transfer::decode(&raw)?;
                self.accept_legacy_conversion_notice(current, notice, turn)?;
            }
        }
        Ok(None)
    }

    pub(super) fn accept_legacy_prefix_seen(
        &mut self, current: &Record, peer: Peer, receipt: Signed<conversion::LegacyPrefixSeen>, turn: &StreamTurn,
    ) -> Result<()> {
        let room = current.id();
        let reader = current.roster.iter().find(|row| row.data.peer == peer).context("Читатель недоступен")?;
        let mut choices = self.repository.legacy_conversion_choices(room)?.context("Состав комнаты недоступен")?;
        let previous = choices.stamp()?;
        let plan = choices.plan().context("Состав комнаты недоступен")?.clone();
        let checked = plan.check(current.opening()?, current.head, &current.roster)?;
        if choices.progress.save_reader(&checked, reader.data.id, receipt)? {
            self.save_legacy_choices(room, Some(previous), choices, turn)?;
        }
        Ok(())
    }

    pub(super) fn accept_legacy_installed(
        &mut self, current: &Record, peer: Peer, receipt: Signed<conversion::Installed>, turn: &StreamTurn,
    ) -> Result<()> {
        let room = current.id();
        let previous_seat = current.roster.iter().find(|row| row.data.peer == peer).context("Участник недоступен")?;
        let stage = self.repository.legacy_conversion_stage(room)?.context("Подготовленный переход недоступен")?;
        ensure!(stage.turn.prepared.len() == stage.turn.plan.seats.len());
        let last = stage.turn.prepared.last().context("Итог состава ещё недоступен")?;
        let checked = stage.turn.plan.check(current.opening()?, current.head, &current.roster)?;
        let mut choices = self.repository.legacy_conversion_choices(room)?.context("Состав комнаты недоступен")?;
        let previous = choices.stamp()?;
        if choices.progress.save_installed(&checked, previous_seat.data.id, last.stage.data.child, &last.after, receipt)? {
            self.save_legacy_choices(room, Some(previous), choices, turn)?;
        }
        Ok(())
    }
}

#[cfg(test)]
impl Owner2 {
    pub(in crate::ordered_dialog::runtime2::groups) fn fixture_resume_legacy_holder_start(
        &mut self, room: Id, publisher: Peer, package: group::Limited<u8, { group::MAX_CONTROL }>,
    ) -> Result<db::groups::ConversionTurn> {
        let current = self.repository.group_record(room)?.context("Fixture room is unavailable")?;
        let initial = self.repository.legacy_room_local_seat(room)?.context("Fixture seat is unavailable")?;
        let saved = self.repository.legacy_conversion_stage(room)?.context("Fixture stage is unavailable")?;
        let link = Link2 {
            c: 0,
            binding: [246; 32],
            generation: 1,
            valid: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(15),
        };
        let expected = self.legacy_transfer(&current, &initial.request, saved.local_leaf, TransferPurpose::Start);
        let outgoing = self.legacy_transport_outgoing(&current, &initial, publisher, &link, 0)?;
        assert!(matches!(outgoing, Some(Preparation::Pull { selected, index: 0 }) if selected == expected));
        let turn = StreamTurn::for_link(&link);
        let exact = Start {
            plan: saved.turn.plan.clone(),
            approvals: saved.turn.approvals.clone(),
            prefix: saved.turn.prefix.clone(),
            first_package: Some(package),
        };
        self.accept_legacy_conversion_start(&current, exact.clone(), &turn.0)?;
        let generation = self.repository.generation();
        self.accept_legacy_conversion_start(&current, exact, &turn.0)?;
        assert_eq!(self.repository.generation(), generation);
        let now = self.repository.legacy_conversion_stage(room)?.context("Fixture stage was not retained")?;
        assert_eq!(now.turn.prepared.len(), 1);
        Ok(now.turn.prepared[0].clone())
    }
}
