//! Local authority capture for an earlier-position Channel reader. The
//! retained reader can never sign for the effective publisher or holder.
use super::*;
use crate::ordered_dialog::runtime2::{
    groups_mls::WorkingMls,
    owner_scoped::LocalScopedDevice,
    recovery_readout::StreamTurn,
};
use kilogram_protocol::recovery_room_v1 as recovery;
use std::sync::atomic::Ordering;

mod authority;
mod dispatch;
mod stage;
mod views;
pub(in crate::ordered_dialog::runtime2) use authority::RoomResumeAuthority;

struct ResumeContext {
    record: Record,
    own: Id,
    prior: db::groups::RecoveryPolicyProof,
    cutover: recovery::ConfirmedCreatorLeaf,
    policy: recovery::VerifiedPolicy,
    decision: Id,
}

impl Owner2 {
    fn resume_context(
        &mut self, scope: db::RecoveryScope, generation: u64, wall: u64, turn: &StreamTurn,
    ) -> Result<ResumeContext> {
        turn.check()?;
        let db::RecoveryScope::Room { room, leaf, revision } = scope else {
            anyhow::bail!("Выбрана другая комната");
        };
        let settings = self.repository.recovery_settings()?;
        ensure!(settings.generation == generation && settings.allows(scope)
            && self.account_network_requested && self.local_scope_authorized && !self.needs_reopen
            && !self.stop.load(Ordering::Acquire) && self.endpoint.is_some()
            && self.route.lan().is_none()
            && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
            && wall >= self.clock_high_water.load(Ordering::Acquire)
            && wall >= self.repository.account_profile()?.wall_high_water
            && !hooks::load()?.authority_read_failure,
            "Разрешение вернуть участие читателя изменилось");
        let record = self.repository.group_record(room)?.context("Канал недоступен")?;
        ensure!(record.kind()? == Kind::Channel && record.phase == Phase::Active
            && record.closure.is_none() && record.conflict.is_none(), "Канал больше не доступен для перехода");
        let local = self.group_self_for(&record)?;
        let own = record.local.as_ref().filter(|row| row.data.peer == local && record.roster.contains(row))
            .context("Участие в канале изменилось")?.data.id;
        let (prior, cutover) = if let Some(active) = self.repository.active_creator_continuation(room)? {
            ensure!(active.scope == scope);
            active.checked(&record)?;
            (active.prior.clone(), active.certificate.clone())
        } else {
            let prior = self.repository.room_recovery_pinned_policy(room)?.context("Политика канала недоступна")?;
            ensure!(own == leaf && prior.policy.data.revision == revision && leaf != prior.policy.data.creator);
            let cutover = if leaf == prior.policy.data.holder {
                self.repository.latest_room_recovery_commit(room)?.context("Смена издателя ещё не подтверждена")?.certificate()
            } else {
                self.repository.room_observed_reader_decision(room)?.context("Смена издателя ещё не подтверждена")?.proof
            };
            (prior, cutover)
        };
        let body = &prior.policy.data;
        ensure!(body.revision == revision && body.allow_cut && body.kind == recovery::Kind::Channel);
        let policy = recovery::Policy::verify(&prior.policy, &prior.receipts, &body.members, body.creator, body.roster)?;
        let checked = policy.check_creator_successor(&cutover.intent, &cutover.proof, body.head, body.roster, cutover.intent.data.key_package)?;
        checked.check_stage(&cutover.holder_stage, &cutover.candidate_stage)?;
        let decision = checked.check_decision(&cutover.holder_stage.data, &cutover.decision)?;
        Ok(ResumeContext { record, own, prior, cutover, policy, decision })
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_current_room_resume_checkpoint(
        &mut self, scope: db::RecoveryScope, generation: u64, reader: Id,
        role: recovery::ResumeRoomRole, observed: Option<&Signed<recovery::ResumeCheckpoint>>, turn: &StreamTurn,
    ) -> Result<Signed<recovery::ResumeCheckpoint>> {
        let wall = now()?;
        let current = self.resume_context(scope, generation, wall, turn)?;
        let prior = &current.prior.policy.data;
        let change = current.record.creator_history.transition_to(current.cutover.holder_stage.data.head)
            .context("Смена издателя больше не подтверждена")?;
        ensure!(change.decision == current.decision && change.after == current.record.creator());
        let checkpoint = recovery::ResumeCheckpoint {
            room: current.record.id(), genesis: prior.genesis, prior_decision: current.decision,
            revision: prior.revision, parent: current.record.head,
            replay_from: self.reader_resume_replay_floor(&current)?,
            roster: current.record.roster.clone(), reader,
        };
        match role {
            recovery::ResumeRoomRole::Publisher => ensure!(current.own == current.cutover.proof.leaf().data.id && observed.is_none()),
            recovery::ResumeRoomRole::Holder => {
                let observed = observed.context("Текущая позиция не подтверждена издателем")?;
                ensure!(current.own == prior.holder && observed.data == checkpoint,
                    "Состав или позиция канала изменились");
                current.policy.check_resume_checkpoint_signature(&current.cutover, observed, recovery::ResumeRoomRole::Publisher)?;
            }
        }
        let signer = self.group_signer(current.record.id())?;
        turn.check()?;
        Ok(current.policy.sign_resume_checkpoint(&current.cutover, &checkpoint, role, &signer)?)
    }

    fn reader_resume_replay_floor(&self, current: &ResumeContext) -> Result<Head> {
        let mut floor = current.record.head;
        for &(parent, child, hash) in current.record.transitions.iter().rev() {
            if child != floor { continue; }
            let transition = self.repository.group_transition(current.record.id(), hash)?;
            ensure!((parent, child) == (transition.data.parent, transition.data.head)
                && parent.epoch.checked_add(1) == Some(child.epoch), "Окно переходов канала изменилось");
            floor = parent;
        }
        let certified = current.cutover.holder_stage.data.head;
        // The separately retained creator replacement still supplies one
        // transition even when it never entered the ordinary window.
        if floor == certified { floor = current.cutover.intent.data.parent; }
        Ok(floor)
    }

    fn resume_reader_display(
        &mut self, current: &ResumeContext, checkpoints: &[Signed<recovery::ResumeCheckpoint>; 2],
    ) -> Result<(Id, Option<recovery::ReaderPosition>)> {
        let checkpoint = &checkpoints[0].data;
        let prior = &current.prior.policy.data;
        ensure!(checkpoint == &checkpoints[1].data && checkpoint.room == current.record.id()
            && checkpoint.prior_decision == current.decision && checkpoint.reader == current.own
            && current.own != prior.holder && current.own != prior.creator
            && current.record.head.epoch < checkpoint.replay_from.epoch
            && current.record.head.epoch >= prior.head.epoch
            && (current.record.head.epoch > prior.head.epoch || current.record.head == prior.head),
            "Выбранный переход читателя относится к другой позиции");
        if current.record.head.epoch >= current.cutover.holder_stage.data.head.epoch {
            let transition = current.record.creator_history.transition_to(current.cutover.holder_stage.data.head)
                .context("Прежний переход издателя не подтверждён локально")?;
            ensure!(transition.decision == checkpoint.prior_decision
                && current.record.creator() == current.cutover.proof.leaf().data.peer,
                "Уже известен другой переход издателя");
        }
        current.policy.check_resume_checkpoint_signature(&current.cutover, &checkpoints[0], recovery::ResumeRoomRole::Publisher)?;
        current.policy.check_resume_checkpoint_signature(&current.cutover, &checkpoints[1], recovery::ResumeRoomRole::Holder)?;
        let epoch = self.repository.channel_epoch(current.record.id(), current.record.head)?;
        ensure!(epoch.prefix.is_none() && epoch.waiting_decision.is_none(),
            "Сначала нужно сверить известное решение канала");
        let saved = epoch.positions.last().map(|position| recovery::ReaderPosition {
            epoch: current.record.head.epoch, height: position.sequence, event: position.event,
        });
        let shown = group::digest(b"kg/room-recovery/display-earlier-reader/v1", &group::encode(
            &(checkpoint, current.record.head, saved), group::MAX_CONTROL,
        )?);
        Ok((shown, saved))
    }

    pub(in crate::ordered_dialog::runtime2) fn reserve_room_resume_reader(
        &mut self, scope: db::RecoveryScope, generation: u64,
        checkpoints: [Signed<recovery::ResumeCheckpoint>; 2], displayed: Id, action: Id, turn: &StreamTurn,
    ) -> Result<recovery::ResumeOffer> {
        let wall = now()?;
        let current = self.resume_context(scope, generation, wall, turn)?;
        let (shown, stored_cursor) = self.resume_reader_display(&current, &checkpoints)?;
        ensure!(shown == displayed, "Граница истории или состав канала изменились");
        if let Some(prior) = self.repository.reader_resume_candidate(scope)? {
            ensure!(prior.checkpoints == checkpoints, "Прежний переход читателя требует сверки");
            return Ok(prior.offer.clone());
        }

        let checkpoint = &checkpoints[0].data;
        let room = current.record.id();
        let old = current.policy.exact_member(current.own)?;
        let identity = self.scoped_room_for(&current.record)?.context("Сохранённое участие недоступно")?;
        let predecessor = identity.recovery_descriptor(&current.record)?;
        let profile = self.repository.account_profile()?;
        let certificate = kilogram_identity::DeviceCertificate::decode_and_verify(&profile.enrollment.certificate)?;
        let root_dir = self.recovery_root_dir.as_ref().context("Защищённое хранилище восстановления недоступно")?;
        let root = kilogram_identity::AccountRootState::load(root_dir)?;
        ensure!(root.account_id().as_bytes() == &profile.account && certificate.device_id() == self.device().device_id(),
            "Профиль восстановления изменился");
        let local = LocalScopedDevice::recover_from_descriptor(&root, &certificate, &predecessor, old.floor, old.floor)?;
        let grant = local.grant();
        let keys = local.keys();
        let request_id = shared_admin::random()?;
        let invitation = recovery::ResumeReader::package_invitation(request_id, room, current.own, checkpoint.parent)?;
        let workspace = WorkingMls::empty(room);
        let leaf = workspace.create_leaf_in(&keys.signing(), group::scoped::peer(grant)?,
            recovery::successor_leaf_id(grant)?, invitation, Kind::Channel.leaf(false))?;
        let key_package = group::Limited::new(workspace.key_package(&leaf)?)?;
        let successor = recovery::SuccessorLeafProof::from_grant(leaf, grant)?;
        let selected = recovery::ResumeReader {
            request: request_id, room, genesis: checkpoint.genesis, policy_revision: checkpoint.revision,
            prior_decision: checkpoint.prior_decision, old_reader: current.own,
            new_reader: recovery::Membership { leaf: successor.leaf().data.id,
                device: successor.leaf().data.peer.device, floor: grant.floor() },
            recorded_head: current.record.head, recorded_cursor: stored_cursor,
            known_gap_digest: None, parent: checkpoint.parent,
            roster: group::digest(b"kg/room-recovery/roster/v1", &group::encode(&checkpoint.roster, group::MAX_CONTROL)?),
            package: group::digest(b"kg/room-recovery/key-package/v1", &key_package),
        };
        let request = selected.sign(&keys.signing())?;
        turn.check()?;
        let offer = recovery::ResumeOffer { request, successor, package: key_package };
        let candidate = db::groups::ReaderResumeCandidate::from_credential(
            checkpoints, offer.clone(), keys, workspace.storage_snapshot()?,
        )?;
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок проверки комнаты")?,
            db::AccountOperation::SaveRoomResumeReader(Box::new(db::groups::SaveReaderResumeCandidate {
                scope, settings_generation: generation, expected_revision: current.record.revision, wall, candidate,
            })), turn)?;
        let saved = self.repository.reader_resume_candidate(scope)?.context("Результат подготовки читателя не подтверждён")?;
        ensure!(saved.offer == offer, "Сохранена другая подготовка читателя");
        Ok(offer)
    }
}
