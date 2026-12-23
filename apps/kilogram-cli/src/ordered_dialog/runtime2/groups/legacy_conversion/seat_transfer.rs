//! A coordinator relays only the exact authorized stage. A Welcome is
//! included only when the target is the seat being installed.
use super::super::*;
use db::groups::{ConversionTurn, LocalConversionStage};
use kilogram_protocol::legacy_room_conversion_v1 as conversion;
use serde::{Deserialize, Serialize};

const CHUNK: usize = 24 * 1024;
const MAX_TRANSFER: usize = 4 * group::MAX_CONTROL;
const TRANSFER: &[u8] = b"kg/room/legacy-conversion/transfer/v1";

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub(super) enum TransferPurpose {
    Plan,
    Start,
    Prefix,
    Seat(u8),
    Final,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct TransferId {
    pub request: group::RequestId,
    pub room: Id,
    pub parent: Head,
    pub recipient: Id,
    pub what: TransferPurpose,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Fragment {
    pub selected: TransferId,
    pub exact: Id,
    pub total: u32,
    pub index: u8,
    pub bytes: group::Limited<u8, CHUNK>,
}

/// Determine what the authenticated old recipient is allowed to receive.
/// The retained stage never gives a continuing participant another
/// participant's Welcome, even if it is encrypted.
pub(super) fn selected_seat(
    record: &Record, stage: &LocalConversionStage, index: usize, target: Peer,
) -> Result<ConversionTurn> {
    let target_leaf = record.roster.iter().find(|row| row.data.peer == target)
        .context("Выбранный участник недоступен")?;
    let found = stage.turn.prepared.get(index).context("Нужный этап ещё не подготовлен")?;
    let mut result = found.clone();
    if result.stage.data.removed != target_leaf.data.id {
        result.welcome = None;
    } else {
        ensure!(result.welcome.is_some(), "Подтверждённое приглашение недоступно");
    }
    Ok(result)
}

pub(super) fn decode<T: Serialize + for<'a> Deserialize<'a>>(raw: &[u8]) -> Result<T> {
    Ok(group::decode(raw, MAX_TRANSFER)?)
}

pub(super) fn part<T: Serialize>(selected: TransferId, index: u8, value: &T) -> Result<Option<Fragment>> {
    let raw = group::encode(value, MAX_TRANSFER)?;
    let start = usize::from(index) * CHUNK;
    if start >= raw.len() { return Ok(None); }
    let exact = group::digest(TRANSFER, &raw);
    let end = raw.len().min(start + CHUNK);
    Ok(Some(Fragment {
        selected, exact, total: u32::try_from(raw.len())?, index,
        bytes: group::Limited::new(raw[start..end].to_vec())?,
    }))
}

/// The Owner has one such slot. All pieces first pass the signed old-carrier
/// header and the current exact local choice. The receiver drives the next
/// index and restarts at zero after reopen or expiry.
pub(in crate::ordered_dialog::runtime2) struct Receiving {
    choice: TransferId,
    binding: Id,
    exact: Id,
    size: usize,
    until: std::time::Instant,
    bytes: Vec<u8>,
}

impl Receiving {
    pub(super) fn index(&self, choice: TransferId, link: &Link2, now: std::time::Instant) -> Option<u8> {
        (self.choice == choice && self.binding == link.binding && now < self.until
            && now < link.deadline && self.bytes.len() < self.size)
            .then(|| self.bytes.len() / CHUNK).and_then(|index| u8::try_from(index).ok())
    }

    pub(super) fn receive(
        place: &mut Option<Self>, choice: TransferId, link: &Link2, frame: Fragment,
        now: std::time::Instant,
    ) -> Result<Option<Vec<u8>>> {
        let total = usize::try_from(frame.total)?;
        let start = usize::from(frame.index) * CHUNK;
        ensure!(choice == frame.selected && (1..=MAX_TRANSFER).contains(&total) && start < total
            && frame.bytes.len() == CHUNK.min(total - start) && frame.exact != [0; 32]
            && now < link.deadline,
            "Часть относится к другому переходу комнаты");
        if place.as_ref().and_then(|state| state.index(choice, link, now)).is_none() {
            ensure!(frame.index == 0, "Ожидается первая часть перехода комнаты");
            let until = link.deadline.min(now + std::time::Duration::from_secs(30));
            *place = Some(Self { choice, binding: link.binding, exact: frame.exact, size: total, until, bytes: Vec::new() });
        }
        let active = place.as_mut().context("Нет выбранного перехода комнаты")?;
        ensure!(active.exact == frame.exact && active.size == total, "Части перехода изменились");
        if start < active.bytes.len() {
            ensure!(active.bytes.get(start..start + frame.bytes.len()) == Some(&frame.bytes[..]),
                "Повтор части перехода изменился");
            return Ok(None);
        }
        ensure!(start == active.bytes.len(), "Ожидается предыдущая часть перехода");
        active.bytes.extend_from_slice(&frame.bytes);
        if active.bytes.len() < total { return Ok(None); }
        let exact = place.take().context("Нет готового перехода комнаты")?;
        ensure!(group::digest(TRANSFER, &exact.bytes) == frame.exact, "Части перехода не совпали");
        Ok(Some(exact.bytes))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Start {
    pub plan: conversion::Plan,
    pub approvals: group::Limited<conversion::Approval, { group::MEMBERS }>,
    pub prefix: Option<conversion::LegacyChannelConversionPrefix>,
    pub first_package: Option<group::Limited<u8, { group::MAX_CONTROL }>>,
}
