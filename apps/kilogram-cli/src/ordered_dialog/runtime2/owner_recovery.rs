//! Account-scoped recovery consent. No secrets or network locators cross IPC.
use super::owner::Owner2;
use super::*;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::ordered_dialog::runtime2) struct DiscoverySettingsView {
    pub generation: u64,
    pub enabled: bool,
    pub unavailable: bool,
    pub contacts: Vec<DiscoveryContactView>,
    pub preparations: Vec<kilogram_runtime_ipc::account3::RecoveryPreparationView>,
    pub rooms: Vec<crate::peer_app::RoomPreparationView>,
    pub room_replacements: Vec<crate::peer_app::RoomReplacementView>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::ordered_dialog::runtime2) struct DiscoveryContactView {
    pub card: String,
    pub slot: u8,
    pub scope: db::RecoveryScope,
    pub allowed: bool,
    pub may_propose: bool,
    pub proposal_pending: bool,
    pub peer_proven: bool,
    pub propose_review: Option<String>,
    pub final_review: Option<String>,
    pub renewing_final: bool,
    pub refusal: Option<String>,
    pub refusal_state: Option<String>,
    pub reviewed: bool,
    pub directions_ready: bool,
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn discovery_settings_view(
        &mut self,
    ) -> Result<DiscoverySettingsView> {
        let current = self.repository.recovery_settings()?;
        if !self.repository.recovery_continuity_ready() {
            // Opening the standard account catalogue precedes the staged
            // upgrades. Room storage need not exist at that point.
            return Ok(DiscoverySettingsView {
                generation: current.generation,
                enabled: false,
                unavailable: true,
                contacts: Vec::new(),
                preparations: Vec::new(),
                rooms: Vec::new(),
                room_replacements: Vec::new(),
            });
        }
        let wall = now()?;
        let mut contacts = Vec::new();
        for (card, slot, scope) in self.repository.direct_recovery_settings_targets()? {
            let source = if current.allows(scope) {
                match self.repository.direct_recovery_proposal_source(scope, wall) {
                    Ok(source) => source,
                    Err(
                        db::Error::Conflict
                        | db::Error::PolicyRejected(_)
                        | db::Error::OwnerMismatch,
                    ) => None,
                    Err(error) => return Err(error.into()),
                }
            } else {
                None
            };
            let basis = source.as_ref().map(|source| source.review_basis()).transpose()?.flatten();
            let retained_review = if let Some(basis) = &basis {
                self.repository.direct_recovery_review(slot)?.filter(|stored| stored.review == basis.review)
            } else { None };
            let propose_review = if self.account_network_requested && self.endpoint.is_some()
                && retained_review.as_ref().is_none_or(|stored| !stored.own_current(wall)) {
                let decision = retained_review.as_ref().map_or(Some(1), |stored| stored.own.signed.data.decision.checked_add(1));
                basis.as_ref().zip(decision).map(|(basis, decision)| basis.review.displayed(decision).map(|id| hex(&id))).transpose()?
            } else { None };
            let staged_final = if current.allows(scope) && self.account_network_requested && self.endpoint.is_some() {
                self.staged_final_display(scope, wall)?
            } else { None };
            let (refusal, refusal_state) = self.displayed_direct_refusal(scope, current.generation)?;
            contacts.push(DiscoveryContactView {
                card: hex(&card),
                slot,
                scope,
                allowed: current.permitted(scope),
                may_propose: self.account_network_requested
                    && self.endpoint.is_some()
                    && source.as_ref().is_some_and(|source| {
                        source.retained_keys.is_none() && source.outgoing.is_none()
                    }),
                proposal_pending: source
                    .as_ref()
                    .is_some_and(|source| source.outgoing.is_some()),
                peer_proven: source.is_some_and(|source| source.observed.is_some()),
                propose_review,
                final_review: if let Some(staged) = staged_final {
                    Some(hex(&staged))
                } else if basis.is_some() && retained_review.as_ref().is_some_and(|row| row.paired_current(wall)) {
                    self.native_final_display(scope, wall)?.map(|value| hex(&value))
                } else { None },
                renewing_final: staged_final.is_some(),
                refusal: refusal.map(|id| hex(&id)),
                refusal_state: refusal_state.map(str::to_owned),
                reviewed: retained_review.is_some(),
                directions_ready: retained_review.is_some_and(|stored| stored.paired_current(wall)),
            });
        }
        let rooms = self.room_preparation_views()?;
        let mut room_replacements = self.room_replacement_views()?;
        room_replacements.extend(self.room_cut_views(current.generation)?);
        for resume in self.capture_room_resume_choices(current.room_grants().collect(), current.generation)? {
            if let Some(row) = room_replacements.iter_mut().find(|row| row.scope == resume.scope && row.choice.is_none()) {
                row.choice = resume.choice;
                row.changed = false;
            } else {
                room_replacements.push(resume);
            }
        }
        for scope in current.room_grants() {
            if rooms.iter().any(|room| room.policy.as_ref().is_some_and(|policy| policy.scope == Some(scope)))
                || room_replacements.iter().any(|room| room.scope == scope && room.show_permission)
            { continue; }
            let db::RecoveryScope::Room { room, .. } = scope else { continue; };
            let title = self.repository.group_record(room)?.map(|record| record.title().to_owned())
                .unwrap_or_else(|| "Сохранённое разрешение комнаты".into());
            room_replacements.push(crate::peer_app::RoomReplacementView { scope, title, allowed: true,
                show_permission: true, choice: None, changed: false });
        }
        Ok(DiscoverySettingsView {
            generation: current.generation,
            enabled: current.enabled,
            unavailable: self.recovery_network_unavailable,
            preparations: self.preparation_views()?,
            rooms,
            room_replacements,
            contacts,
        })
    }

    pub(in crate::ordered_dialog::runtime2) fn set_recovery_network(
        &mut self,
        expected: u64,
        enabled: bool,
        scope: Option<db::RecoveryScope>,
        action: Id,
    ) -> Result<DiscoverySettingsView> {
        ensure!(
            action != [0; 32] && self.account_network_requested && !self.needs_reopen,
            "Настройка восстановления пока недоступна"
        );
        let wall = now()?;
        let profile = self.repository.account_profile()?;
        ensure!(
            !enabled || wall >= profile.wall_high_water,
            "Время настройки восстановления изменилось"
        );
        let current = self.discovery_settings_view()?;

        ensure!(
            current.generation == expected,
            "Настройка сетевого поиска изменилась"
        );
        let unchanged = match scope {
            None => current.enabled == enabled,
            Some(scope) => current
                .contacts
                .iter()
                .any(|contact| contact.scope == scope && contact.allowed == enabled),
        };
        if unchanged && !self.recovery_network_unavailable {
            return Ok(current);
        }
        self.revoke_recovery_dispatches();
        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let generation = self.repository.generation();
        let result = self.repository.account_commit(
            generation,
            action,
            db::AccountOperation::RecoverySettings(db::RecoverySettingsUpdate {
                expected,

                edit: scope.map_or(db::RecoverySettingsEdit::Network(enabled), |scope| {
                    db::RecoverySettingsEdit::Scope {
                        scope,
                        allowed: enabled,
                    }
                }),
            }),
            &mut || {
                if stop.load(Ordering::Acquire) || enabled && clock.load(Ordering::Acquire) > wall {
                    return Err(db::Error::PolicyRejected(
                        "recovery settings no longer current",
                    ));
                }
                Ok(())
            },
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
        }
        result?;
        if scope.is_none() && !enabled { self.clear_room_preparation(); }
        self.recovery_network_unavailable = false;
        self.catalogue_changes.send_replace(());
        self.discovery_settings_view()
    }
}

#[path = "owner_readout.rs"]
mod readout;

#[path = "owner_recovery_routes.rs"]
mod routes;
