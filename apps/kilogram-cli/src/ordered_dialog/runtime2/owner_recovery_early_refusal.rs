//! Owner bridge for cancelling a durable NativeFinalReadout.
//! Use the same displayed control with a different token domain.
use super::*;

impl Owner2 {
    pub(super) fn projected_provisional_refusal(
        &self,
        scope: db::RecoveryScope,
        settings: u64,
    ) -> Result<Option<(Id, Id, Subject, bool)>> {
        if !self.local_scope_authorized || self.needs_reopen || self.stop.load(Ordering::Acquire) {
            return Ok(None);
        }
        let prefs = self.repository.recovery_settings()?;
        if prefs.generation != settings || !prefs.permitted(scope) {
            return Ok(None);
        }
        let Some((checkpoint, subject, peer_refusal)) = self.repository.provisional_direct_cancellation(scope)? else {
            return Ok(None);
        };
        let encoded = kilogram_protocol::groups_v1::encode(&(scope, settings, checkpoint, subject, &peer_refusal), 1024)?;
        let token = kilogram_protocol::groups_v1::digest(b"kg/direct-recovery/display-provisional-refusal/v1", &encoded);
        Ok(Some((token, checkpoint, subject, peer_refusal.is_some())))
    }

    pub(super) fn cancel_provisional_final_direct(
        &mut self, scope: db::RecoveryScope, settings: u64, displayed: Id, action: Id,
    ) -> Result<()> {
        let (token, checkpoint, subject, _) = self.projected_provisional_refusal(scope, settings)?
            .context("Показанная смена устройства изменилась")?;
        ensure!(token == displayed, "Показанная смена устройства изменилась");
        let wall = now()?;
        let work = db::AccountOperation::CancelProvisionalDirectFinal(db::CancelProvisionalDirectFinal {
            scope, settings_generation: settings, checkpoint, displayed: subject, wall,
        });
        self.finish_direct_refusal(scope, work, wall, action, None)
    }
}
