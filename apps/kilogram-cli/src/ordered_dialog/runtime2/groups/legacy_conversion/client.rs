//! Dispatch only the exact old-room decision visible in the current client.
use super::super::*;
use crate::peer_app::LegacyRoomPreparationAction as Choice;

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn choose_legacy_room_preparation(
        &mut self, room: Id, head: Head, generation: u64, chosen: Choice, action: Id,
    ) -> Result<()> {
        let current = self.group_record_exact(room, head)?;
        let view = self.legacy_room_preparation_view(&current)?.context("Подготовка комнаты недоступна")?;
        ensure!(self.repository.recovery_settings()?.generation == generation && view.actions.contains(&chosen),
            "Подготовка выбранной комнаты изменилась");
        match chosen {
            Choice::SelectHolder { seat, displayed } => {
                let old = current.roster.get(seat).context("Участник изменился")?;
                self.begin_legacy_room_conversion(room, head, old.data.id, parse_id(&displayed)?, action)
            }
            Choice::SelectLocalSeat { displayed } => {
                let entry = self.repository.observed_legacy_conversion(room)?.context("Предложение изменилось")?;
                self.select_legacy_room_seat(room, head, entry.request, parse_id(&displayed)?, action)
            }
            Choice::ConfirmPlan { displayed } => {
                let local = current.local.as_ref().context("Участие недоступно")?;
                let plan = if local.data.peer == current.creator() {
                    self.repository.legacy_conversion_coordinator_plan(room)?
                } else {
                    self.repository.observed_legacy_conversion(room)?.and_then(|entry| entry.observed_plan)
                }.context("Состав комнаты изменился")?;
                self.approve_legacy_conversion_plan(room, head, plan, parse_id(&displayed)?, action)
            }
        }
    }
}
