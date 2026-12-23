//! Prepare only the selected legacy seat on a detached MLS provider.
use super::*;
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

impl Owner2 {
    pub(super) fn legacy_room_choice(record: &Record, request: &Signed<conversion::ConversionRequest>) -> Result<Id> {
        let current = record.local.as_ref().context("Действующее место в комнате недоступно")?;
        let selected = conversion::ConversionRequest::verify(request, record.opening()?, record.head, &record.roster)?;
        Ok(group::digest(b"kg/vault/legacy-room-conversion/display-seat/v1", &postcard::to_allocvec(&(
            request, selected.place(current.data.id)?,
        ))?))
    }

    pub(super) fn select_legacy_room_seat(
        &mut self, room: Id, head: Head, request: Signed<conversion::ConversionRequest>, displayed: Id, action: Id,
    ) -> Result<()> {
        let current = self.group_record_exact(room, head)?;
        let local = current.local.as_ref().context("Действующее место в комнате недоступно")?;
        ensure!(current.phase == Phase::Active && current.roster.contains(local) && !current.current_scoped()?
            && self.group_self()? == local.data.peer
            && current.conflict.is_none() && current.closure.is_none() && current.pending.is_none()
            && Self::legacy_room_choice(&current, &request)? == displayed, "Выбранный состав комнаты изменился");
        if let Some(retained) = self.repository.legacy_room_local_seat(room)? {
            ensure!(retained.request == request, "Другая смена участия уже подготовлена");
            return Ok(());
        }
        let kind = current.kind()?;
        let selected = conversion::ConversionRequest::verify(&request, current.opening()?, current.head, &current.roster)?;
        let place = selected.place(local.data.id)?;
        ensure!(current.creator() != local.data.peer, "Создатель уже выбрал своё новое место в предложении");
        let profile = self.repository.account_profile()?;
        let certificate = kilogram_identity::DeviceCertificate::decode_and_verify(&profile.enrollment.certificate)?;
        let root_path = self.recovery_root_dir.as_ref().context("Хранилище удостоверений недоступно")?;
        let root = kilogram_identity::AccountRootState::load(root_path)?;
        ensure!(root.account_id().as_bytes() == &profile.account && certificate.device_id() == self.device().device_id(),
            "Профиль удостоверений изменился");
        let candidate = super::super::owner_scoped::LocalScopedDevice::issue(&root, &certificate, wire::ScopedIdentityScope {
            purpose: match kind { Kind::Group => wire::ScopedPurpose::Group, Kind::Channel => wire::ScopedPurpose::Channel },
            id: room, incarnation: place.incarnation,
        })?;
        let scoped = candidate.room_keys()?;
        let new_peer = group::scoped::peer(candidate.grant())?;
        let workspace = WorkingMls::empty(room);
        let next = workspace.create_leaf_in(&scoped.signer(), new_peer, place.incarnation, displayed, kind.leaf(false))?;
        let proof = group::scoped::ScopedLeafProof::from_grant(kind, request.data.publisher.leaf().data.peer,
            next.clone(), candidate.grant())?;
        let package = workspace.key_package(&next)?;
        let offer = selected.sign_offer(local.data.id, proof, package, &self.group_signer(room)?)?;
        let value = db::groups::LegacyLocalSeat::from_prepared(request, offer, candidate.keys(), workspace.snapshot()?)?;
        let wall = now()?;
        let change = db::AccountOperation::StoreLegacyLocalSeat(Box::new(db::groups::StoreLegacyLocalSeat {
            room, wall, expected_revision: current.revision, displayed, value: Box::new(value),
        }));
        let turn = super::super::recovery_readout::StreamTurn::bounded();
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок подготовки участия")?, change, &turn.0)
    }
}

impl Owner2 {
    pub(super) fn begin_legacy_room_conversion(
        &mut self, room: Id, head: Head, holder: Id, displayed: Id, action: Id,
    ) -> Result<()> {
        let current = self.group_record_exact(room, head)?;
        let old_creator = current.local.as_ref().context("Действующий создатель недоступен")?;
        let kind = current.kind()?;
        let chosen = group::digest(b"kg/legacy-room-conversion/choose-current-holder/v1", &postcard::to_allocvec(&(
            room, head, current.creator(), holder,
        ))?);
        ensure!(displayed == chosen && !current.current_scoped()? && current.phase == Phase::Active
            && current.roster.contains(old_creator) && current.roster.len() >= 2
            && current.creator() == self.group_self()? && old_creator.data.peer == current.creator()
            && current.pending.is_none() && current.closure.is_none() && current.conflict.is_none()
            && current.roster.iter().any(|leaf| leaf.data.id == holder && leaf != old_creator),
            "Участники или назначение хранителя изменились");
        if let Some(known) = self.repository.legacy_room_local_seat(room)? {
            ensure!(known.request.data.head == head && known.request.data.holder == holder,
                "В этой комнате уже подготовлено другое изменение");
            return Ok(());
        }
        let profile = self.repository.account_profile()?;
        let certificate = kilogram_identity::DeviceCertificate::decode_and_verify(&profile.enrollment.certificate)?;
        let root_path = self.recovery_root_dir.as_ref().context("Хранилище удостоверений недоступно")?;
        let root = kilogram_identity::AccountRootState::load(root_path)?;
        ensure!(root.account_id().as_bytes() == &profile.account && certificate.device_id() == self.device().device_id(),
            "Профиль удостоверений изменился");
        let request = shared_admin::random()?;
        let own = shared_admin::random()?;
        let places = current.roster.iter().map(|leaf| Ok(conversion::ReplacementPlace {
            old: leaf.data.id,
            incarnation: if leaf == old_creator { own } else { shared_admin::random()? },
        })).collect::<Result<Vec<_>>>()?;
        let mut places = places;
        places.sort_unstable_by_key(|seat| seat.old);
        let candidate = super::super::owner_scoped::LocalScopedDevice::issue(&root, &certificate, wire::ScopedIdentityScope {
            purpose: match kind { Kind::Group => wire::ScopedPurpose::Group, Kind::Channel => wire::ScopedPurpose::Channel },
            id: room, incarnation: own,
        })?;
        let room_keys = candidate.room_keys()?;
        let peer = group::scoped::peer(candidate.grant())?;
        let workspace = WorkingMls::empty(room);
        let next = workspace.create_leaf_in(&room_keys.signer(), peer, own, [0; 32], kind.leaf(true))?;
        let publisher = group::scoped::ScopedLeafProof::from_grant(kind, peer, next.clone(), candidate.grant())?;
        let body = conversion::ConversionRequest::capture(current.opening()?, head, &current.roster, request,
            holder, publisher.clone(), group::Limited::new(places)?)?;
        let old_signer = self.group_signer(room)?;
        let signed = body.sign(current.opening()?, head, &current.roster, &old_signer)?;
        let selected = conversion::ConversionRequest::verify(&signed, current.opening()?, head, &current.roster)?;
        let shown = Self::legacy_room_choice(&current, &signed)?;
        let offer = selected.sign_offer(old_creator.data.id, publisher, workspace.key_package(&next)?, &old_signer)?;
        let seat = db::groups::LegacyLocalSeat::from_prepared(signed, offer, candidate.keys(), workspace.snapshot()?)?;
        let wall = now()?;
        let work = db::AccountOperation::StoreLegacyLocalSeat(Box::new(db::groups::StoreLegacyLocalSeat {
            room, wall, expected_revision: current.revision, displayed: shown, value: Box::new(seat),
        }));
        let turn = super::super::recovery_readout::StreamTurn::bounded();
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок подготовки участия")?, work, &turn.0)
    }
}

mod client;
mod preparation;
pub(in crate::ordered_dialog::runtime2) mod seat_transfer;
mod transport;
mod stage_turns;
mod prefix;
pub(in crate::ordered_dialog::runtime2) use prefix::PendingPrefixReceipt;
mod view;
mod turns;
mod finish;

mod anchor;

#[cfg(test)]
pub(super) use turns::SelectedConversionTurn;
