//! Initial consent collection over a current old-room Direct carrier.
//!
//! A new local seat is selected by the user. Receiving an offer or a plan
//! cannot reserve the local seat or cast either of its approvals.
use super::super::*;
use super::seat_transfer::{Fragment, TransferId, TransferPurpose};
use serde::{Deserialize, Serialize};
use crate::ordered_dialog::runtime2::recovery_readout::StreamTurn;
use db::groups::{LegacyConversionChoices, ObservedLegacyConversion};
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

const MARKER: &[u8] = b"KGROOM-LEGACY-CONVERSION/1\0";
const OUTER: &[u8] = b"room-scoped-conversion/1/legacy-outer";

#[derive(Serialize, Deserialize)]
pub(super) enum Preparation {
    Request(Signed<conversion::ConversionRequest>),
    Offer(Signed<conversion::ConversionSeatOffer>),
    Approval(conversion::Approval),
    Pull { selected: TransferId, index: u8 },
    Piece(Fragment),
    PrefixSeen(Signed<conversion::LegacyPrefixSeen>),
    Installed(Signed<conversion::Installed>),
}

impl Preparation {
    fn kind(&self) -> conversion::ControlKind {
        match self {
            Self::Request(_) => conversion::ControlKind::Observe,
            Self::Offer(_) => conversion::ControlKind::Offer,
            Self::Approval(_) | Self::PrefixSeen(_) => conversion::ControlKind::Approve,
            Self::Installed(_) => conversion::ControlKind::Installed,
            Self::Pull { .. } | Self::Piece(_) => conversion::ControlKind::Readback,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Frame {
    header: Signed<conversion::Control>,
    body: group::Limited<u8, { group::MAX_CONTROL }>,
}

impl Owner2 {
    fn legacy_preparation_roles(&mut self, link: &Link2, record: &Record, peer: Peer) -> Result<(Id, Id)> {
        ensure!(self.group_link(link)? == peer && db::scoped_context_index(link.c).is_none());
        ensure!(record.phase == Phase::Active && record.conflict.is_none() && record.pending.is_none()
            && record.closure.is_none() && !record.current_scoped()?);
        let own = record.local.as_ref().context("Участие недоступно")?;
        ensure!(own.data.peer == self.group_self()? && record.roster.contains(own));
        let other = record.roster.iter().find(|row| row.data.peer == peer).context("Участник изменился")?;
        ensure!(own.data.peer == record.creator() || peer == record.creator());
        Ok((own.data.id, other.data.id))
    }

    fn sign_legacy_preparation(
        &mut self, link: &Link2, record: &Record, target: Peer,
        request: &Signed<conversion::ConversionRequest>, body: Preparation,
    ) -> Result<Packet> {
        let (from, to) = self.legacy_preparation_roles(link, record, target)?;
        self.sign_legacy_frame(link, record, target, request, &record.roster, [from, to], body)
    }

    fn sign_legacy_frame(
        &mut self, link: &Link2, record: &Record, target: Peer,
        request: &Signed<conversion::ConversionRequest>, roster: &group::Roster, places: [Id; 2], body: Preparation,
    ) -> Result<Packet> {
        let local = self.group_self()?;
        let chosen = request.data.head;
        let choice = conversion::ConversionRequest::verify(request, record.opening()?, chosen, roster)?;
        let [from, to] = places;
        let body_kind = body.kind();
        let raw = group::encode(&body, group::MAX_CONTROL)?;
        let header = choice.sign_control(conversion::Control {
            room: record.id(), parent: chosen, request: request.data.request, basis: choice.reference(),
            from, to, carrier: link.binding, kind: body_kind, body: conversion::CurrentRequest::control_digest(&raw)?,
        }, local, target, link.binding, &raw, &self.device)?;
        let encoded = group::encode(&Frame { header, body: group::Limited::new(raw)? }, group::MAX_CONTROL - MARKER.len())?;
        Ok(Signed::new(&self.device, OUTER, group::Message {
            group: record.id(), head: chosen, target: target.device,
            payload: Payload::ScopedControl { control: group::Limited::new([MARKER, &encoded].concat())? },
        }, group::MAX_CONTROL)?)
    }

    pub(in crate::ordered_dialog::runtime2::groups) fn legacy_preparation_packet(
        &mut self, link: &Link2, target: Peer, record: &Record, preparation_turn: usize,
    ) -> Result<Option<Packet>> {
        if db::scoped_context_index(link.c).is_some() || !self.repository.recovery_continuity_ready() {
            return Ok(None);
        }
        let Some(own) = record.local.as_ref() else { return Ok(None); };
        if record.current_scoped()? || record.phase != Phase::Active || record.pending.is_some()
            || record.closure.is_some() || record.conflict.is_some()
            || !record.roster.iter().any(|row| row.data.peer == target)
            || own.data.peer != record.creator() && target != record.creator()
        {
            return Ok(None);
        }
        let Some(seat) = self.repository.legacy_room_local_seat(record.id())? else { return Ok(None); };
        if seat.request.data.head != record.head { return Ok(None); }
        let Some(body) = self.legacy_transport_outgoing(record, &seat, target, link, preparation_turn)? else {
            return Ok(None);
        };
        self.sign_legacy_preparation(link, record, target, &seat.request, body).map(Some)
    }

    pub(in crate::ordered_dialog::runtime2) fn legacy_preparation_payload(payload: &[u8]) -> bool {
        payload.starts_with(MARKER)
    }

    pub(in crate::ordered_dialog::runtime2::groups) fn receive_legacy_preparation(
        &mut self, link: &Link2, peer: Peer, message: &Packet, payload: &[u8], permit: Option<&StreamTurn>,
    ) -> Result<Option<Option<Packet>>> {
        let Some(payload) = payload.strip_prefix(MARKER) else { return Ok(None); };
        let turn = permit.context("Сеанс смены участия завершён")?;
        turn.check()?;
        ensure!(self.repository.recovery_continuity_ready());
        let room = message.data.group;
        let record = self.repository.group_record(room)?.context("Комната недоступна")?;
        if record.current_scoped()? {
            return self.receive_legacy_finish_readback(link, peer, &record, message, payload).map(Some);
        }
        ensure!(record.head == message.data.head);
        let (recipient, author) = self.legacy_preparation_roles(link, &record, peer)?;
        let local = self.group_self()?;
        ensure!(message.data.target == local.device);
        message.verify(peer.device, OUTER, group::MAX_CONTROL)?;
        let frame: Frame = group::decode(payload, group::MAX_CONTROL - MARKER.len())?;
        ensure!(frame.header.data.from == author && frame.header.data.to == recipient);
        let body: Preparation = group::decode(&frame.body, group::MAX_CONTROL)?;
        ensure!(frame.header.data.kind == body.kind());
        let prior = self.repository.observed_legacy_conversion(room)?;
        let seat = self.repository.legacy_room_local_seat(room)?;
        let origin = match &body {
            Preparation::Request(origin) => origin,
            _ => &seat.as_ref().context("Предложение комнаты недоступно")?.request,
        }.clone();
        let request = conversion::ConversionRequest::verify(&origin, record.opening()?, record.head, &record.roster)?;
        request.verify_control(&frame.header, peer, local, link.binding, &frame.body)?;
        match body {
            Preparation::Request(request) => {
                if let Some(known) = prior {
                    ensure!(request == known.request, "Выбрано другое предложение комнаты");
                } else {
                    self.save_legacy_observation(room, None, ObservedLegacyConversion {
                        request, prior_peer: peer, old_roster: record.roster, observed_plan: None,
                    }, turn)?;
                }
            }
            Preparation::Offer(offer) => {
                let own = seat.context("Предложение комнаты недоступно")?;
                let prior = self.repository.legacy_conversion_choices(room)?;
                let mut next = match prior.as_ref() {
                    Some(known) => known.clone(),
                    None => LegacyConversionChoices::from_local_choice(&record, &own)?,
                };
                if next.observe_offer(record.opening()?, record.head, &record.roster, peer, offer)? {
                    self.save_legacy_choices(room, prior.as_ref().map(LegacyConversionChoices::stamp).transpose()?,
                        next.clone(), turn)?;
                }
                if let Some(plan) = next.candidate_plan(record.opening()?, record.head, &record.roster)? {
                    let previous = next.stamp()?;
                    if next.confirm_coordinator_plan(record.opening()?, record.head, &record.roster, plan)? {
                        self.save_legacy_choices(room, Some(previous), next, turn)?;
                    }
                }
            }
            Preparation::Approval(approval) => {
                let mut choices = self.repository.legacy_conversion_choices(room)?.context("Состав комнаты недоступен")?;
                let previous = choices.stamp()?;
                if choices.observe_approval(record.opening()?, record.head, &record.roster, peer, approval)? {
                    self.save_legacy_choices(room, Some(previous), choices, turn)?;
                }
            }
            Preparation::Pull { selected, index } => {
                let reply = self.read_legacy_transport_piece(&record, &origin, peer, selected, index)?;
                return reply.map(|body| self.sign_legacy_preparation(link, &record, peer, &origin, body)).transpose().map(Some);
            }
            Preparation::Piece(part) => {
                let reply = self.accept_legacy_transport_piece(&record, &origin, peer, link, part, turn)?;
                return reply.map(|body| self.sign_legacy_preparation(link, &record, peer, &origin, body)).transpose().map(Some);
            }
            Preparation::PrefixSeen(receipt) => self.accept_legacy_prefix_seen(&record, peer, receipt, turn)?,
            Preparation::Installed(receipt) => self.accept_legacy_installed(&record, peer, receipt, turn)?,
        }
        Ok(Some(None))
    }

    fn receive_legacy_finish_readback(
        &mut self, link: &Link2, peer: Peer, record: &Record, message: &Packet, payload: &[u8],
    ) -> Result<Option<Packet>> {
        ensure!(db::scoped_context_index(link.c).is_none() && self.group_link(link)? == peer);
        let saved = self.repository.legacy_conversion_readback(record.id())?.context("Итог комнаты недоступен")?;
        let local = self.group_self()?;
        ensure!(record.opening()?.data.creator == local && message.data.head == saved.parent()
            && message.data.target == local.device);
        message.verify(peer.device, OUTER, group::MAX_CONTROL)?;
        let frame: Frame = group::decode(payload, group::MAX_CONTROL - MARKER.len())?;
        let Preparation::Pull { selected, index } = group::decode(&frame.body, group::MAX_CONTROL)? else {
            return Ok(None);
        };
        ensure!(selected.what == TransferPurpose::Final && frame.header.data.kind == conversion::ControlKind::Readback);
        let origin = saved.request();
        let roster = saved.roster();
        let verified = conversion::ConversionRequest::verify(origin, record.opening()?, saved.parent(), roster)?;
        verified.verify_control(&frame.header, peer, local, link.binding, &frame.body)?;
        let reply = self.legacy_finish_piece(record, &saved, peer, selected, index)?;
        reply.map(|body| self.sign_legacy_frame(link, record, peer, origin, roster,
            [frame.header.data.to, frame.header.data.from], body)).transpose()
    }

    pub(super) fn save_legacy_observation(
        &mut self, room: Id, expected: Option<Id>, value: ObservedLegacyConversion, turn: &StreamTurn,
    ) -> Result<()> {
        let wall = now()?;
        let changed = db::AccountOperation::StoreObservedLegacyConversion(Box::new(
            db::groups::StoreObservedLegacyConversion { room, expected, wall, value: Box::new(value) }
        ));
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок предложения комнаты")?,
            changed, turn)
    }

    pub(super) fn save_legacy_choices(
        &mut self, room: Id, expected: Option<Id>, value: LegacyConversionChoices, turn: &StreamTurn,
    ) -> Result<()> {
        let wall = now()?;
        let changed = db::AccountOperation::StoreLegacyConversionChoices(Box::new(
            db::groups::StoreLegacyConversionChoices { room, expected, wall, value: Box::new(value) }
        ));
        self.commit_room_recovery_work(shared_admin::random()?, wall, wall.checked_add(15).context("Срок решения комнаты")?,
            changed, turn)
    }
}
