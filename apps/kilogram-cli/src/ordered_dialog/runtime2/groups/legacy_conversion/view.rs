use super::super::*;
use crate::peer_app::{LegacyRoomPreparationAction, LegacyRoomPreparationState, LegacyRoomPreparationView};

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2::groups) fn legacy_room_preparation_view(&self, current: &Record)
        -> Result<Option<LegacyRoomPreparationView>> {
        if !self.repository.recovery_continuity_ready() || current.phase != Phase::Active
            || current.closure.is_some() || current.conflict.is_some()
        {
            return Ok(None);
        }
        let room = current.id();
        let generation = self.repository.recovery_settings()?.generation;
        let local = current.local.as_ref().context("Участие недоступно")?;
        if current.current_scoped()? || current.pending.is_some() {
            return Ok(None);
        }
        let mut view = LegacyRoomPreparationView {
            state: LegacyRoomPreparationState::WaitingForPlan, actions: Vec::new(),
        };
        if self.repository.legacy_conversion_stage(room)?.is_some() {
            view.state = LegacyRoomPreparationState::Applying;
            return Ok(Some(view));
        }
        if self.repository.legacy_conversion_vote(room)?.is_some() {
            view.state = LegacyRoomPreparationState::AwaitingParticipants;
            return Ok(Some(view));
        }
        let seat = self.repository.legacy_room_local_seat(room)?;
        let pending = self.repository.observed_legacy_conversion(room)?;
        if let Some(selected) = seat {
            let plan = if current.creator() == local.data.peer {
                self.repository.legacy_conversion_coordinator_plan(room)?
            } else {
                pending.and_then(|entry| entry.observed_plan)
            };
            if let Some(plan) = plan.filter(|plan| plan.old_head == current.head) {
                view.state = LegacyRoomPreparationState::PlanReady;
                let shown = db::groups::LegacyConversionVote::display(&selected.request, &plan, local.data.id, generation)?;
                view.actions.push(LegacyRoomPreparationAction::ConfirmPlan { displayed: hex(&shown) });
            }
        } else if let Some(request) = pending {
            view.state = LegacyRoomPreparationState::Invitation;
            view.actions.push(LegacyRoomPreparationAction::SelectLocalSeat {
                displayed: hex(&Self::legacy_room_choice(current, &request.request)?),
            });
        } else if current.creator() == local.data.peer && current.roster.len() >= 2 && self.account_network_requested {
            view.state = LegacyRoomPreparationState::ChooseHolder;
            for (seat, member) in current.roster.iter().enumerate() {
                if member == local { continue; }
                let bytes = postcard::to_allocvec(&(room, current.head, current.creator(), member.data.id))?;
                let shown = group::digest(b"kg/legacy-room-conversion/choose-current-holder/v1", &bytes);
                view.actions.push(LegacyRoomPreparationAction::SelectHolder { seat, displayed: hex(&shown) });
            }
        } else {
            return Ok(None);
        }
        Ok(Some(view))
    }
}
