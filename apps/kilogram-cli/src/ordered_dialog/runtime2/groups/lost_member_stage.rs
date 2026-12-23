//! The issuer approves the exact observed return and saves its detached MLS
//! provider before an applicable Welcome can be released.
use super::*;
use crate::ordered_dialog::runtime2::{groups_mls::Replacement, recovery_readout::StreamTurn};
use kilogram_protocol::recovery_room_v1 as recovery;

impl Owner2 {
    pub(super) fn lost_member_issuer_view(
        &self, record: &Record, wall: u64,
    ) -> Result<Option<crate::peer_app::RoomReplacementView>> {
        use crate::peer_app::{RoomReplacementChoice, RoomReplacementView};
        let Some(pinned) = self.repository.room_recovery_current_policy(record.id())? else { return Ok(None); };
        let old = &pinned.policy.data;
        if record.phase != Phase::Active || record.closure.is_some() || record.conflict.is_some()
            || record.pending.is_some() || record.local.as_ref().is_none_or(|leaf|
                leaf.data.id != old.creator || leaf.data.peer != record.creator() || !record.roster.contains(leaf))
        {
            return Ok(None);
        }
        let scope = db::RecoveryScope::Room { room: record.id(), leaf: old.creator, revision: old.revision };
        let settings = self.repository.recovery_settings()?;
        if !self.account_network_requested || !self.local_scope_authorized || self.needs_reopen
            || !settings.allows(scope) || self.endpoint.is_none()
        {
            return Ok(None);
        }
        let choice = if let Some(stage) = self.repository.room_lost_member_issuer_stage(record.id())? {
            if wall >= stage.staged.issuer_stage.data.expires {
                let previous = stage.staged.checkpoint.data.old_member.leaf;
                let place = record.roster.iter().position(|row| row.data.id == previous)
                    .context("Показанный участник больше не входит в состав")? + 1;
                Some(RoomReplacementChoice::RenewMemberIssuer { displayed: hex(&stage.staged.display()?), place })
            } else {
                None
            }
        } else if let Some(observed) = self.repository.room_lost_member_offer(scope, wall)? {
            let previous = observed.checkpoint.data.old_member.leaf;
            let place = record.roster.iter().position(|row| row.data.id == previous)
                .context("Показанный участник больше не входит в состав")? + 1;
            Some(RoomReplacementChoice::StageMemberIssuer { displayed: hex(&observed.display()?), place })
        } else {
            return Ok(None);
        };
        Ok(Some(RoomReplacementView { scope, title: record.title().to_owned(),
            allowed: settings.permitted(scope), show_permission: false, choice, changed: false }))
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_observed_lost_member(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id, turn: &StreamTurn,
    ) -> Result<()> {
        let endpoint = self.endpoint.as_ref().map(|(_, current)| *current.id.as_bytes())
            .context("Адрес издателя недоступен")?;
        self.check_lost_member_probe_session(scope, generation, endpoint, turn)?;
        let wall = now()?;
        let db::RecoveryScope::Room { room, leaf, revision } = scope else {
            anyhow::bail!("Выбрана другая комната");
        };
        let record = self.repository.group_record(room)?.context("Комната недоступна")?;
        let own = self.group_self_for(&record)?;
        let local = record.local.as_ref()
            .filter(|value| value.data.id == leaf && value.data.peer == own && record.roster.contains(value))
            .context("Действующая роль изменилась")?;
        let prior = self.repository.room_recovery_current_policy(room)?.context("Политика этой комнаты изменилась")?;
        let body = &prior.policy.data;
        ensure!(record.phase == Phase::Active && record.creator() == own
            && record.pending.is_none() && record.closure.is_none() && record.conflict.is_none()
            && body.creator == leaf && body.revision == revision,
            "Действующая комната не допускает эту замену");
        let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&record.roster, group::MAX_CONTROL)?);
        let policy = prior.validate(&record, roster)?;
        let signer = self.group_signer(room)?;
        let before = self.repository.group_secrets(room)?.context("Состояние MLS недоступно")?;

        let (staged, deadline, renew) = if let Some(saved) = self.repository.room_lost_member_issuer_stage(room)? {
            let mut retained = saved.staged.clone();
            let previous = retained.display()?;
            ensure!(displayed == previous && wall >= retained.issuer_stage.data.expires
                && retained.checkpoint.data.head == record.head && retained.checkpoint.data.roster == record.roster,
                "Сначала сверяйте уже подготовленное место");
            let checked = retained.checked(&policy, None)?;
            let replacement = checked.stage_with(retained.issuer_stage.data.child, &retained.after, &retained.commit,
                &retained.welcome, saved.direction.reader(), wall, &signer)?;
            let deadline = replacement.data.expires;
            retained.issuer_stage = replacement;
            let stage = db::groups::LostMemberIssuerStage::from_replacement(
                retained, &before, saved.provider(), saved.direction.clone(),
            )?;
            (stage, deadline, Some(previous))
        } else {
            let observed = self.repository.checked_lost_member_issuer_offer(scope, displayed, wall)?
                .context("Показанный запрос участия изменился")?;
            let current = observed.checkpoint.data.head;
            ensure!(observed.settings_generation == generation && current == record.head
                && observed.checkpoint.data.roster == record.roster, "Показанная смена относится к другому составу");
            let checked = policy.check_lost_member_candidate(&observed.checkpoint, None, &observed.candidate)?;
            let previous = observed.candidate.intent.data.previous.leaf;
            let selected = observed.candidate.leaf.leaf();
            let identity = self.scoped_room_for(&record)?.context("Контекстное участие недоступно")?;
            for survivor in record.roster.iter().filter(|row| row.data.id != previous) {
                let proof = identity.proof(survivor.data.id)?;
                ensure!(proof.leaf() == survivor, "Состав комнаты изменился");
                proof.verify(record.kind()?, record.id(), record.creator())?;
            }
            let after = group::Roster::new(record.roster.iter().map(|member| {
                if member.data.id == previous { selected.clone() } else { member.clone() }
            }).collect())?;
            let workspace = self.group_protect(room)?;
            let detached = workspace.replace_leaf(&Replacement {
                parent: record.head, before: &record.roster, after: &after, holder: local, removed: previous,
                added: selected, added_package: observed.candidate.intent.data.package,
            }, &observed.candidate.package)?;
            let (publisher, reader) = super::recovery_routes::fresh_room_publication()?;
            let stage = checked.stage_with(detached.head, &after, &detached.commit, &detached.welcome, &reader, wall, &signer)?;
            let deadline = stage.data.expires;
            let staged = recovery::LostMemberStagedWelcome {
                checkpoint: observed.checkpoint.clone(), candidate: observed.candidate.clone(), issuer_stage: stage, after,
                commit: group::Limited::new(detached.commit)?, welcome: group::Limited::new(detached.welcome)?,
                issuer_readback: reader.clone(),
            };
            staged.checked(&policy, None)?;
            let direction = db::groups::LostMemberIssuerDirection::from_local(reader, publisher)?;
            let stage = db::groups::LostMemberIssuerStage::from_replacement(
                staged, &before, workspace.storage_snapshot()?, direction,
            )?;
            (stage, deadline, None)
        };
        let work = db::AccountOperation::SaveLostMemberIssuerStage(Box::new(db::groups::SaveLostMemberIssuerStage {
            scope, settings_generation: generation, expected_revision: record.revision, wall, displayed, renew, sealed: staged,
        }));
        self.commit_room_recovery_work(action, wall, deadline, work, turn)
    }
}
