//! Resolve preparation against the actual ordinary admission. A context
//! identifier arriving on the recovery ALPN does not establish membership.
use super::{owner::Owner2, owner_scoped::LocalScopedDevice, recovery_readout::StreamTurn, *};
use iroh::EndpointAddr;
use kilogram_identity::{AccountRootState, DeviceCertificate, DeviceIdentity, ScopedGrant};
use kilogram_protocol::{
    groups_v1::{Limited, Signed},
    recovery_direct_v1::{
        CarrierPreparation, PreparationGrant, PreparationReport, PreparationTerms, PrepareHello,
        Role, Session,
    },
    recovery_route_v1::ReadKey,
};
use kilogram_runtime_ipc::account3::{ContextRef3, RecoveryPreparationView};
use kilogram_state::{PreparationTarget, RecoveryPairAddress};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use zeroize::Zeroizing;

const PREPARATION_WINDOW: u64 = 10 * 60;

fn reprepare_stamp(subject: &kilogram_protocol::recovery_direct_v1::Subject) -> Result<Id> {
    use kilogram_protocol::groups_v1 as group;
    Ok(group::digest(b"kg/direct-recovery/display-reprepare/v1", &group::encode(subject, group::MAX_CONTROL)?))
}

#[derive(Clone)]
pub(super) struct PreparationAuthorization {
    target: db::contacts::ContextRef,
    action: Id,
    carrier: CarrierPreparation,
    role: Role,
    permission: db::DirectRecoveryPreparationPermission,
    allowed: Arc<AtomicBool>,
    lease: super::owner::Lease2,
}

impl PreparationAuthorization {
    pub(super) fn role(&self) -> Role {
        self.role
    }
    pub(super) fn carrier(&self) -> &CarrierPreparation {
        &self.carrier
    }

    pub(super) fn check(&self) -> Result<()> {
        let wall = now()?;
        ensure!(
            self.allowed.load(Ordering::Acquire)
                && self.permission.current(wall)
                && self.lease.valid.load(Ordering::Acquire)
                && self.lease.connection.close_reason().is_none()
                && Instant::now() < self.lease.deadline
                && wall < self.lease.wall_deadline,
            "Разрешение или обычная связь изменились"
        );
        Ok(())
    }
}

pub(super) struct PreparationDial {
    pub slot: u8,
    pub remote: EndpointAddr,
    pub authorization: PreparationAuthorization,
}

struct OldDirect {
    slot: u8,
    primary: u8,
    target: PreparationTarget,
    epochs: [Id; 2],
    recovery_generation: u64,
    role: Role,
    endpoints: [Id; 2],
    devices: [Id; 2],
    scoped: Option<db::ScopedAdvanceBasis>,
    lease: super::owner::Lease2,
}

impl Owner2 {
    pub(super) fn preparation_views(&mut self) -> Result<Vec<RecoveryPreparationView>> {
        if self
            .repository
            .recovery_continuity_layout()?
            .upgrade
            .is_none()
        {
            return Ok(Vec::new());
        }
        let wall = now()?;
        let registered = self.repository.registered_context_slots()?;
        let current = self.repository.exportable_direct_preparations()?;
        let mut views = Vec::new();
        for slot in 0..db::contacts::MAX_RELATIONSHIPS as u8 {
            let permit = self.repository.recovery_preparation_permission(slot)?;
            let progress = self.repository.direct_recovery_preparation_progress(slot)?;
            let completed = self.repository.direct_recovery_cutover(slot)?
                .filter(|cutover| cutover.phase() == db::DirectRecoveryPhase::BothCommitted)
                .map(|cutover| cutover.local_subject()).transpose()?;
            let renewed = completed.is_some();
            let requested = permit.filter(|_| !renewed).map(|permission| permission.address());
            let target = if let Some(address) = requested {
                db::contacts::ContextRef {
                    relationship: address.card,
                    context: address.wire[0],
                }
            } else {
                let Some(c) = db::scoped_context_at(slot * 2) else {
                    continue;
                };
                let active = if registered.contains(&c) && self.repository.relationship_ready(c)? {
                    c
                } else {
                    slot * 2
                };
                if !registered.contains(&active) || !self.repository.relationship_ready(active)? {
                    continue;
                }
                let snapshot = self.snapshot(active)?;
                let Some(target) = snapshot.context_ref else {
                    continue;
                };
                let second = active
                    .checked_add(1)
                    .context("Вторая линия переписки недоступна")?;
                if !snapshot.head.active
                    || snapshot.head.blocked.is_some()
                    || !registered.contains(&second)
                {
                    continue;
                }
                let other = self.snapshot(second)?;
                if !other.head.active
                    || other.head.blocked.is_some()
                    || other
                        .context_ref
                        .is_none_or(|reference| reference.relationship != target.relationship)
                {
                    continue;
                }
                target
            };
            let expired = !renewed && permit.is_some_and(|permission| !permission.current(wall));
            let ready = !renewed && current.iter().any(|entry| entry.proof.slot() == slot);
            let approved = progress
                .as_ref()
                .is_some_and(|progress| progress.local_approved());
            let displayed = if !renewed && !expired && !approved {
                progress
                    .as_ref()
                    .map(|progress| progress.review())
                    .transpose()?
                    .flatten()
                    .map(|id| hex(&id))
            } else {
                None
            };
            views.push(RecoveryPreparationView {
                target: ContextRef3 {
                    relationship: hex(&target.relationship),
                    context: hex(&target.context),
                },
                permission: completed.as_ref().map(reprepare_stamp).transpose()?
                    .or_else(|| permit.map(|permission| permission.action)).map(|id| hex(&id)),
                renew_after_replacement: renewed,
                waiting: !renewed && permit.is_some() && !expired && !ready && displayed.is_none(),
                displayed,
                expired,
                approved,
                ready,
                can_cancel: !renewed && permit.is_some()
                    && progress
                        .as_ref()
                        .is_none_or(|progress| progress.can_discard()),
            });
        }
        Ok(views)
    }

    fn old_direct_for_preparation(
        &mut self,
        target: db::contacts::ContextRef,
        wall: u64,
    ) -> Result<OldDirect> {
        let primary = self.repository.resolve_context(target)?.ordinal();
        let scoped_index = db::scoped_context_index(primary);
        let ordinal = scoped_index.unwrap_or(usize::from(primary));
        ensure!(ordinal % 2 == 0 && ordinal / 2 < db::contacts::MAX_RELATIONSHIPS);
        let slot = (ordinal / 2) as u8;
        let (first, current) = self.require(primary, true)?;
        let next = primary
            .checked_add(1)
            .context("Вторая линия переписки недоступна")?;
        let (second, other) = self.require(next, false)?;
        ensure!(
            !self.stop.load(Ordering::Acquire)
                && first.head.active
                && second.head.active
                && first.head.blocked.is_none()
                && second.head.blocked.is_none()
                && first.head.role == second.head.role
                && first.context_ref == Some(target)
                && second
                    .context_ref
                    .is_some_and(|reference| reference.relationship == target.relationship)
                && current.peers.each_ref().map(|value| value.cert_ref())
                    == other.peers.each_ref().map(|value| value.cert_ref()),
            "Переписка изменилась"
        );
        current.check_time(&first, wall)?;
        other.check_time(&second, wall)?;
        let role = if first.head.role == 0 {
            Role::Coordinator
        } else {
            Role::Partner
        };
        let epochs = [
            first.head.epoch.context("Нет прежней эпохи")?,
            second.head.epoch.context("Нет прежней эпохи")?,
        ];
        let address = RecoveryPairAddress {
            card: target.relationship,
            wire: [first.head.context, second.head.context],
        };
        let devices = current
            .peers
            .each_ref()
            .map(|peer| *peer.certificate().device_id().as_bytes());
        let lease = self.leases[context_index(primary)]
            .as_ref()
            .context("Связь с собеседником не подтверждена")?
            .clone();
        let mut endpoints = [*lease.connection.remote_id().as_bytes(); 2];
        endpoints[role.index()] = *self
            .endpoint
            .as_ref()
            .context("Маршрут недоступен")?
            .1
            .id
            .as_bytes();
        let scoped = if scoped_index.is_some() {
            Some(self.repository.scoped_advance_basis(target)?)
        } else {
            None
        };
        let target = if scoped.is_some() {
            PreparationTarget::Scoped(address)
        } else {
            PreparationTarget::Legacy(address)
        };
        Ok(OldDirect {
            slot,
            primary,
            target,
            epochs,
            recovery_generation: self.repository.direct_recovery_generation_floor(slot)?,
            role,
            endpoints,
            devices,
            scoped,
            lease,
        })
    }

    fn new_preparation_material(
        &mut self,
        old: &OldDirect,
        carrier: CarrierPreparation,
        root_dir: &Path,
    ) -> Result<db::DirectRecoveryPreparationProgress> {
        let address = match old.target {
            PreparationTarget::Legacy(address) | PreparationTarget::Scoped(address) => address,
        };
        ensure!(
            carrier.selected_lanes == address.wire && carrier.selected_epochs == old.epochs
                && carrier.terms.generation == old.recovery_generation,
            "Подготовка относится к другой переписке"
        );
        let (grant, keys) = if let Some(basis) = &old.scoped {
            ensure!(
                carrier.terms.scope == basis.scope
                    && carrier.terms.lanes == basis.wire
                    && carrier.terms.epochs == basis.epochs,
                "Контекстное участие изменилось"
            );
            let keys = self.repository.scoped_pair_keys(old.primary)?;
            let own = ScopedGrant::decode(&basis.grants[old.role.index()])?;
            ensure!(own.floor() == basis.known[old.role.index()]);
            (own, keys)
        } else {
            // Legacy retains only the local authenticated mapping. Use the
            // existing contextual authority issuance procedure, with
            // independent signing/encryption keys for the recovery pair.
            ensure!(
                carrier
                    .terms
                    .lanes
                    .iter()
                    .all(|lane| !address.wire.contains(lane))
                    && carrier
                        .terms
                        .epochs
                        .iter()
                        .all(|epoch| !old.epochs.contains(epoch)),
                "Новая пара должна иметь собственные контексты"
            );
            let profile = self.repository.account_profile()?;
            let root = AccountRootState::load(root_dir)?;
            let certificate =
                DeviceCertificate::decode_and_verify(&profile.enrollment.certificate)?;
            ensure!(
                root.account_id().as_bytes() == &profile.account
                    && certificate.device_id() == self.device().device_id(),
                "Локальное удостоверение изменилось"
            );
            let devices = LocalScopedDevice::issue(&root, &certificate, carrier.terms.scope)?;
            (devices.grant().clone(), devices.keys())
        };
        let publication = DeviceIdentity::generate()?;
        let own = PreparationGrant {
            grant: Limited::new(grant.encode()?)?,
            read: ReadKey::new(*publication.device_id().as_bytes(), shared_admin::random()?)?,
        };
        Ok(db::DirectRecoveryPreparationProgress::new(
            old.slot,
            old.target,
            carrier,
            old.role,
            keys,
            own,
            Zeroizing::new(publication.secret_bytes()),
        )?)
    }

    fn preparation_signer(&self, old: &OldDirect) -> Result<DeviceIdentity> {
        if old.scoped.is_some() {
            Ok(self.repository.scoped_pair_keys(old.primary)?.signing())
        } else {
            Ok(DeviceIdentity::from_secret_bytes(
                self.device().secret_bytes(),
            ))
        }
    }
}

impl OldDirect {
    fn address(&self) -> RecoveryPairAddress {
        match self.target {
            PreparationTarget::Legacy(address) | PreparationTarget::Scoped(address) => address,
        }
    }

    fn fresh_terms(&self) -> Result<CarrierPreparation> {
        let pair = shared_admin::random()?;
        let (scope, lanes, epochs) = match &self.scoped {
            Some(basis) => (basis.scope, basis.wire, basis.epochs),
            None => (
                wire::ScopedIdentityScope {
                    purpose: wire::ScopedPurpose::Direct,
                    id: shared_admin::random()?,
                    incarnation: shared_admin::random()?,
                },
                [shared_admin::random()?, shared_admin::random()?],
                [shared_admin::random()?, shared_admin::random()?],
            ),
        };
        Ok(CarrierPreparation {
            selected_lanes: self.address().wire,
            selected_epochs: self.epochs,
            terms: PreparationTerms {
                request: shared_admin::random()?,
                pair,
                scope,
                generation: self.recovery_generation,
                checkpoint: shared_admin::random()?,
                lanes,
                epochs,
            },
        })
    }
}

impl Owner2 {
    fn new_preparation_authorization(
        &mut self,
        target: db::contacts::ContextRef,
        old: &OldDirect,
        permission: db::DirectRecoveryPreparationPermission,
        carrier: CarrierPreparation,
    ) -> PreparationAuthorization {
        let entry = &mut self.recovery_preparation_permits[usize::from(old.slot)];
        let allowed = match entry {
            Some((prior, permit)) if *prior == permission.action => permit.clone(),
            _ => {
                if let Some((_, permit)) = entry.take() {
                    permit.store(false, Ordering::Release);
                }
                let permit = Arc::new(AtomicBool::new(true));
                *entry = Some((permission.action, permit.clone()));
                permit
            }
        };
        PreparationAuthorization {
            target,
            action: permission.action,
            carrier,
            role: old.role,
            permission,
            allowed,
            lease: old.lease.clone(),
        }
    }

    fn revoke_preparation_permission(&mut self, slot: u8) {
        if let Some((_, permit)) = self.recovery_preparation_permits[usize::from(slot)].take() {
            permit.store(false, Ordering::Release);
        }
    }
    pub(super) fn refresh_recovery_preparation_window(&mut self) -> Result<()> {
        let mut until = 0;
        if self.repository.is_contacts() {
            for slot in 0..db::contacts::MAX_RELATIONSHIPS as u8 {
                if let Some(permission) = self.repository.recovery_preparation_permission(slot)? {
                    until = until.max(permission.until);
                }
            }
        }
        self.recovery_preparation_until = until;
        Ok(())
    }

    fn preparation_permission(
        &mut self,
        old: &OldDirect,
        action: Option<Id>,
        wall: u64,
    ) -> Result<db::DirectRecoveryPreparationPermission> {
        let permission = self
            .repository
            .recovery_preparation_permission(old.slot)?
            .context("Подготовка не разрешена для этой переписки")?;
        ensure!(
            permission.target == old.target
                && permission.epochs == old.epochs
                && permission.role == old.role
                && permission.current(wall)
                && action.is_none_or(|action| action == permission.action),
            "Разрешение на подготовку изменилось или истекло"
        );
        Ok(permission)
    }

    pub(super) fn allow_recovery_preparation(
        &mut self,
        target: db::contacts::ContextRef,
        previous: Option<Id>,
        action: Id,
    ) -> Result<()> {
        let wall = now()?;
        let old = self.old_direct_for_preparation(target, wall)?;
        let completed = self.repository.direct_recovery_cutover(old.slot)?.map(|cutover| {
            ensure!(cutover.phase() == db::DirectRecoveryPhase::BothCommitted && old.scoped.is_some(),
                "Сначала завершите прежнюю смену устройства");
            Ok::<_, anyhow::Error>(cutover.local_subject()?)
        }).transpose()?;
        ensure!(
            self.repository
                .recovery_continuity_layout()?
                .upgrade
                .is_some()
                && self.route.lan().is_none()
                && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly,
            "Подготовка недоступна для этой переписки"
        );
        let retained = self.repository.recovery_preparation_permission(old.slot)?;
        if retained.is_some_and(|permission| {
            permission.action == action && permission.target == old.target && permission.epochs == old.epochs
        }) {
            return Ok(());
        }
        let previous = if let Some(subject) = &completed {
            ensure!(previous == Some(reprepare_stamp(subject)?), "Подтверждённая смена устройства изменилась");
            retained.map(|permission| permission.action)
        } else {
            previous
        };
        let permission = db::DirectRecoveryPreparationPermission {
            slot: old.slot,
            action,
            target: old.target,
            epochs: old.epochs,
            role: old.role,
            allowed_from: wall,
            until: wall
                .checked_add(PREPARATION_WINDOW)
                .context("Срок подготовки недоступен")?,
        };
        self.revoke_preparation_permission(old.slot);
        if let Some(subject) = &completed {
            // A removed grant changes the account-wide policy version. Do not
            // revoke unrelated in-flight permits if that grant is already absent.
            let cutover = self.repository.direct_recovery_cutover(old.slot)?
                .context("Подтверждённая смена устройства изменилась")?;
            ensure!(cutover.local_subject()? == *subject);
            let prior = &cutover.intent().prior;
            if self.repository.recovery_settings()?.permitted(db::RecoveryScope::Direct {
                slot: old.slot, pair: prior.pair, generation: prior.generation,
            }) {
                self.revoke_recovery_dispatches();
            }
        }
        self.commit_preparation(
            db::AccountOperation::RecoveryPreparationPermission(
                db::EditDirectRecoveryPreparationPermission {
                    slot: old.slot,
                    previous,
                    permission: Some(permission),
                    completed,
                    wall,
                },
            ),
            action,
            permission,
            None,
            Some(&old.lease),
        )?;
        self.recovery_preparation_until = self.recovery_preparation_until.max(permission.until);
        Ok(())
    }

    fn commit_preparation(
        &mut self,
        operation: db::AccountOperation,
        action: Id,
        permission: db::DirectRecoveryPreparationPermission,
        turn: Option<(&StreamTurn, &PreparationAuthorization)>,
        lease: Option<&super::owner::Lease2>,
    ) -> Result<()> {
        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let generation = self.repository.generation();
        let result = self
            .repository
            .account_commit(generation, action, operation, &mut || {
                let wall =
                    now().map_err(|_| db::Error::PolicyRejected("Direct preparation clock"))?;
                if stop.load(Ordering::Acquire)
                    || wall < clock.load(Ordering::Acquire)
                    || !permission.current(wall)
                    || lease.is_some_and(|lease| !lease.valid.load(Ordering::Acquire)
                        || lease.connection.close_reason().is_some() || Instant::now() >= lease.deadline || wall >= lease.wall_deadline)
                    || turn.is_some_and(|(turn, authorization)| {
                        turn.check().is_err() || authorization.check().is_err()
                    })
                    || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
                {
                    return Err(db::Error::PolicyRejected(
                        "Direct recovery preparation is no longer current",
                    ));
                }
                Ok(())
            });
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        result?;
        self.catalogue_changes.send_replace(());
        Ok(())
    }

    fn save_preparation_progress(
        &mut self,
        progress: db::DirectRecoveryPreparationProgress,
        expected: Option<Id>,
        ready: Option<db::ReadyDirectRecovery>,
        permission: db::DirectRecoveryPreparationPermission,
        wall: u64,
        action: Id,
        turn: Option<(&StreamTurn, &PreparationAuthorization)>,
    ) -> Result<()> {
        if expected == Some(progress.stamp()?) {
            return Ok(());
        }
        self.commit_preparation(
            db::AccountOperation::SaveDirectRecoveryPreparationProgress(Box::new(
                db::SaveDirectRecoveryPreparationProgress {
                    slot: progress.slot(),
                    expected,
                    permission: Some(permission.action),
                    next: Some(progress),
                    ready,
                    wall,
                },
            )),
            action,
            permission,
            turn,
            None,
        )
    }

    pub(super) fn approve_recovery_preparation(
        &mut self,
        target: db::contacts::ContextRef,
        displayed: Id,
        action: Id,
    ) -> Result<()> {
        let wall = now()?;
        let old = self.old_direct_for_preparation(target, wall)?;
        let permission = self.preparation_permission(&old, None, wall)?;
        let mut progress = self
            .repository
            .direct_recovery_preparation_progress(old.slot)?
            .context("Предложение о подготовке недоступно")?;
        let expected = progress.stamp()?;
        progress.approve(displayed)?;
        self.save_preparation_progress(
            progress,
            Some(expected),
            None,
            permission,
            wall,
            action,
            None,
        )
    }

    pub(super) fn cancel_recovery_preparation(
        &mut self,
        target: db::contacts::ContextRef,
        expected: Id,
        action: Id,
    ) -> Result<()> {
        for slot in 0..db::contacts::MAX_RELATIONSHIPS as u8 {
            let Some(permission) = self.repository.recovery_preparation_permission(slot)? else {
                continue;
            };
            let address = permission.address();
            if address.card != target.relationship || address.wire[0] != target.context {
                continue;
            }
            ensure!(permission.action == expected, "Подготовка изменилась");
            self.revoke_preparation_permission(slot);
            let stop = self.stop.clone();
            let generation = self.repository.generation();
            let outcome = self.repository.account_commit(
                generation,
                action,
                db::AccountOperation::RecoveryPreparationPermission(
                    db::EditDirectRecoveryPreparationPermission {
                        slot,
                        previous: Some(expected),
                        permission: None,
                        completed: None,
                        wall: now()?,
                    },
                ),
                &mut || {
                    if stop.load(Ordering::Acquire) {
                        return Err(db::Error::PolicyRejected("OwnerStopped"));
                    }
                    Ok(())
                },
            );
            if self.repository.requires_reopen() {
                self.needs_reopen = true;
                self.invalidate();
            }
            outcome?;
            self.refresh_recovery_preparation_window()?;
            self.catalogue_changes.send_replace(());
            return Ok(());
        }
        anyhow::bail!("Подготовка больше недоступна")
    }

    pub(super) fn schedule_recovery_preparations(
        &mut self,
        wall: u64,
    ) -> Result<Vec<PreparationDial>> {
        if wall >= self.recovery_preparation_until
            || !self.account_network_requested
            || self.needs_reopen
            || self.stop.load(Ordering::Acquire)
            || self.route.lan().is_some()
            || self.route.effective()? == kilogram_transport_iroh::RoutePolicy::RelayOnly
        {
            return Ok(Vec::new());
        }
        let Some(root) = self.recovery_root_dir.clone() else {
            return Ok(Vec::new());
        };
        let mut jobs = Vec::new();
        for slot in 0..db::contacts::MAX_RELATIONSHIPS as u8 {
            let Some(permission) = self.repository.recovery_preparation_permission(slot)? else {
                continue;
            };
            if !permission.current(wall) || permission.role != Role::Coordinator {
                continue;
            }
            let address = permission.address();
            let target = db::contacts::ContextRef {
                relationship: address.card,
                context: address.wire[0],
            };
            let Ok(old) = self.old_direct_for_preparation(target, wall) else {
                continue;
            };
            if self
                .preparation_permission(&old, Some(permission.action), wall)
                .is_err()
            {
                continue;
            }
            let progress = match self.repository.direct_recovery_preparation_progress(slot)? {
                Some(progress) => progress,
                None => {
                    let progress =
                        self.new_preparation_material(&old, old.fresh_terms()?, &root)?;
                    self.save_preparation_progress(
                        progress.clone(),
                        None,
                        None,
                        permission,
                        wall,
                        shared_admin::random()?,
                        None,
                    )?;
                    progress
                }
            };
            if progress.peer_observed_ours() {
                continue;
            }
            let snapshot = self.snapshot(old.primary)?;
            let raw = snapshot
                .spec
                .peer_locator
                .context("Маршрут собеседника недоступен")?;
            let remote = self
                .route
                .remote(&wire::ParsedRuntimeLocator2::parse(&raw)?)?;
            ensure!(*remote.id.as_bytes() == old.endpoints[1]);
            let authorization =
                self.new_preparation_authorization(target, &old, permission, *progress.carrier());
            jobs.push(PreparationDial {
                slot,
                remote,
                authorization,
            });
        }
        Ok(jobs)
    }

    pub(super) fn admit_preparation(
        &mut self,
        hello: &PrepareHello,
        own_endpoint: Id,
        remote: Id,
        turn: &StreamTurn,
    ) -> Result<PreparationAuthorization> {
        turn.check()?;
        hello.carrier.check()?;
        let wall = now()?;
        for slot in 0..db::contacts::MAX_RELATIONSHIPS as u8 {
            let Some(permission) = self.repository.recovery_preparation_permission(slot)? else {
                continue;
            };
            let address = permission.address();
            if address.wire != hello.carrier.selected_lanes || !permission.current(wall) {
                continue;
            }
            let target = db::contacts::ContextRef {
                relationship: address.card,
                context: address.wire[0],
            };
            let old = self.old_direct_for_preparation(target, wall)?;
            self.preparation_permission(&old, Some(permission.action), wall)?;
            ensure!(
                old.role == Role::Partner
                    && old.endpoints == [remote, own_endpoint]
                    && hello.carrier.selected_epochs == old.epochs,
                "Сеанс подготовки относится к другой переписке"
            );
            if let Some(progress) = self.repository.direct_recovery_preparation_progress(slot)? {
                ensure!(
                    progress.carrier() == &hello.carrier,
                    "Предложение подготовки изменилось"
                );
            }
            return Ok(self.new_preparation_authorization(target, &old, permission, hello.carrier));
        }
        anyhow::bail!("Подготовка не подтверждена для этой связи")
    }

    fn current_preparation_turn(
        &mut self,
        authorization: &PreparationAuthorization,
        claim: &Session,
        turn: &StreamTurn,
    ) -> Result<(OldDirect, db::DirectRecoveryPreparationPermission, u64)> {
        turn.check()?;
        authorization.check()?;
        let wall = now()?;
        let old = self.old_direct_for_preparation(authorization.target, wall)?;
        let permission = self.preparation_permission(&old, Some(authorization.action), wall)?;
        ensure!(
            old.role == authorization.role
                && old.endpoints == claim.endpoints
                && authorization.carrier.selected_epochs == old.epochs
                && authorization.carrier.selected_lanes == old.address().wire
                && claim.subject == authorization.carrier.subject(old.role)?,
            "Связь или выбор подготовки изменились"
        );
        Ok((old, permission, wall))
    }

    pub(super) fn sign_preparation_holder(
        &mut self,
        authorization: &PreparationAuthorization,
        claim: Session,
        turn: &StreamTurn,
    ) -> Result<Signed<Session>> {
        let (old, _, _) = self.current_preparation_turn(authorization, &claim, turn)?;
        Ok(authorization
            .carrier
            .sign_holder(claim, &self.preparation_signer(&old)?)?)
    }

    fn verify_preparation_peer(
        &self,
        old: &OldDirect,
        carrier: &CarrierPreparation,
        local: &Session,
        peer: &Signed<Session>,
    ) -> Result<()> {
        let role = if old.role == Role::Coordinator {
            Role::Partner
        } else {
            Role::Coordinator
        };
        let expected = Session {
            subject: carrier.subject(role)?,
            ..local.clone()
        };
        Ok(carrier.verify_holder(&expected, peer, old.devices[role.index()])?)
    }

    pub(super) fn preparation_after_peer_proof(
        &mut self,
        authorization: &PreparationAuthorization,
        claim: Session,
        peer: Signed<Session>,
        turn: &StreamTurn,
    ) -> Result<(Signed<Session>, PreparationReport)> {
        let (old, _, _) = self.current_preparation_turn(authorization, &claim, turn)?;
        self.verify_preparation_peer(&old, &authorization.carrier, &claim, &peer)?;
        let progress = self
            .repository
            .direct_recovery_preparation_progress(old.slot)?
            .context("Предложение подготовки больше недоступно")?;
        ensure!(progress.carrier() == &authorization.carrier);
        Ok((
            authorization
                .carrier
                .sign_holder(claim, &self.preparation_signer(&old)?)?,
            progress.report()?,
        ))
    }

    pub(super) fn merge_authenticated_preparation(
        &mut self,
        authorization: PreparationAuthorization,
        claim: Session,
        peer: Signed<Session>,
        report: PreparationReport,
        turn: &StreamTurn,
    ) -> Result<PreparationReport> {
        let (old, permission, wall) =
            self.current_preparation_turn(&authorization, &claim, turn)?;
        self.verify_preparation_peer(&old, &authorization.carrier, &claim, &peer)?;
        if let Some(basis) = &old.scoped {
            let grant = ScopedGrant::decode(&report.grant.grant)?;
            ensure!(
                grant.floor() == basis.known[1 - old.role.index()],
                "Контекстное удостоверение изменилось"
            );
        }
        let (mut progress, expected) = match self
            .repository
            .direct_recovery_preparation_progress(old.slot)?
        {
            Some(progress) => {
                ensure!(progress.carrier() == &authorization.carrier);
                let expected = progress.stamp()?;
                (progress, Some(expected))
            }
            None => {
                let root = self
                    .recovery_root_dir
                    .clone()
                    .context("Корень локального аккаунта недоступен")?;
                (
                    self.new_preparation_material(&old, authorization.carrier, &root)?,
                    None,
                )
            }
        };
        let ready = progress.merge(report)?;
        let outcome = progress.report()?;
        self.save_preparation_progress(
            progress,
            expected,
            ready,
            permission,
            wall,
            shared_admin::random()?,
            Some((turn, &authorization)),
        )?;
        Ok(outcome)
    }
}
