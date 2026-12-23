//! Execute one explicitly authorized conversion seat on a detached MLS state.
use super::*;
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

pub(in crate::ordered_dialog::runtime2) struct ConversionSeat<'a> {
    pub checked: &'a conversion::Checked<'a>,
    pub approvals: &'a [conversion::Approval],
    pub index: usize,
    pub parent: group::Head,
    pub before: &'a group::Roster,
}

pub(in crate::ordered_dialog::runtime2) struct ConvertedSeat {
    pub stage: group::Signed<conversion::Stage>,
    pub after: group::Roster,
    pub commit: Vec<u8>,
    pub welcome: Option<Vec<u8>>,
}

impl WorkingMls {
    pub(in crate::ordered_dialog::runtime2) fn write_conversion_seat(
        &self, turn: ConversionSeat<'_>, package: &[u8], scoped_signer: &DeviceIdentity,
    ) -> Result<ConvertedSeat> {
        turn.checked.check_approvals(turn.approvals)?;
        let choice = turn.checked.seat_step(turn.index, turn.parent, turn.before)?;
        turn.checked.check_package(choice.removed, package)?;
        ensure!(scoped_signer.device_id().as_bytes() == &choice.committer.data.peer.device,
            "Ключ подписи участника изменился");
        let args = super::recovery::Replacement {
            parent: turn.parent, before: turn.before, after: &choice.after,
            holder: choice.committer, removed: choice.removed, added: choice.added, added_package: choice.package,
        };
        let prepared = self.replace_leaf(&args, package)?;
        let stage = turn.checked.sign_stage(turn.index, turn.parent, prepared.head, turn.before, &choice.after,
            &prepared.commit, &prepared.welcome, scoped_signer)?;
        turn.checked.check_stage(turn.index, turn.parent, turn.before, &choice.after,
            &stage, &prepared.commit, &prepared.welcome, turn.approvals)?;
        Ok(ConvertedSeat { stage, after: choice.after, commit: prepared.commit, welcome: Some(prepared.welcome) })
    }

    pub(in crate::ordered_dialog::runtime2) fn apply_conversion_seat(
        &self, turn: ConversionSeat<'_>, saved: &ConvertedSeat,
    ) -> Result<()> {
        ensure!(saved.welcome.is_none(), "Постороннее назначение Welcome");
        turn.checked.check_continuing_stage(turn.index, turn.parent, turn.before, &saved.after,
            &saved.stage, &saved.commit, turn.approvals)?;
        let choice = turn.checked.seat_step(turn.index, turn.parent, turn.before)?;
        let args = super::recovery::Replacement {
            parent: turn.parent, before: turn.before, after: &saved.after,
            holder: choice.committer, removed: choice.removed, added: choice.added, added_package: choice.package,
        };
        self.advance_replacement(&args, saved.stage.data.child, &saved.commit)
    }

    pub(in crate::ordered_dialog::runtime2) fn join_conversion_seat(
        &self, turn: ConversionSeat<'_>, saved: &ConvertedSeat, local_previous: group::Id,
        selected: &group::Signed<group::Leaf>,
    ) -> Result<()> {
        let welcome = saved.welcome.as_deref().context("Выбранный Welcome недоступен")?;
        turn.checked.check_stage(turn.index, turn.parent, turn.before, &saved.after,
            &saved.stage, &saved.commit, welcome, turn.approvals)?;
        let choice = turn.checked.seat_step(turn.index, turn.parent, turn.before)?;
        ensure!(choice.removed == local_previous && choice.added == selected,
            "Подготовленное место в комнате изменилось");
        self.welcome(welcome, choice.committer.data.peer, selected, saved.stage.data.child, &saved.after)
    }
}
