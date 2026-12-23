//! Owner half of the first restored-side proposal. This draft carries
//! neither an ordinary send permission nor a native application session.
use super::owner::Owner2;
use super::owner_scoped::LocalScopedDevice;
use super::recovery_readout::StreamTurn;
use super::*;
use kilogram_identity::{AccountRootState, DeviceCertificate, DeviceIdentity};
use kilogram_protocol::{
    recovery_direct_v1::{Predecessor, ProposalHolder, ProposeHello, Role, Session},
    recovery_route_v1::ReadKey,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use zeroize::Zeroizing;

#[path = "owner_recovery_review.rs"]
mod review;
#[path = "owner_recovery_rehearsal.rs"]
pub(in crate::ordered_dialog::runtime2) mod rehearsal;

#[derive(Clone)]
pub(super) struct ProposedAuthority {
    scope: db::RecoveryScope,
    settings: u64,
    endpoints: [Id; 2],
    hello: ProposeHello,
    role: Role,
    prior: Predecessor,
    permitted: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
}

impl ProposedAuthority {
    pub(super) fn role(&self) -> Role {
        self.role
    }

    pub(super) fn subject(&self) -> Result<kilogram_protocol::recovery_direct_v1::Subject> {
        Ok(self.hello.subject(&self.prior, self.role)?)
    }

    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            self.permitted.load(Ordering::Acquire) && !self.stopping.load(Ordering::Acquire),
            "Разрешение восстановления изменилось"
        );
        Ok(())
    }
}

impl Owner2 {
    pub(super) fn begin_recovery_proposal(
        &mut self,
        scope: db::RecoveryScope,
        displayed_settings: u64,
        action: Id,
    ) -> Result<()> {
        let wall = now()?;
        let settings = self.repository.recovery_settings()?;
        ensure!(
            settings.generation == displayed_settings
                && settings.allows(scope)
                && self.account_network_requested
                && !self.needs_reopen
                && !self.stop.load(Ordering::Acquire)
                && self.route.lan().is_none()
                && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly,
            "Разрешение восстановления этой связи изменилось"
        );
        let source = self
            .repository
            .direct_recovery_proposal_source(scope, wall)?
            .context("Подготовленная связь недоступна")?;
        ensure!(
            source.retained_keys.is_none(),
            "Выбрана не восстановленная связь"
        );
        if source.outgoing.is_some() {
            return Ok(());
        }
        let floor = source.ready.proof.anchor().initial.floors[source.ready.proof.role().index()];
        let local = self.repository.account_profile()?;
        let root_dir = self
            .recovery_root_dir
            .clone()
            .context("Корень восстановленного профиля недоступен")?;
        let root = AccountRootState::load(root_dir)?;
        let cert = DeviceCertificate::decode_and_verify(&local.enrollment.certificate)?;
        ensure!(
            root.account_id().as_bytes() == &local.account
                && cert.device_id() == self.device().device_id(),
            "Восстановленный профиль изменился"
        );
        let device = LocalScopedDevice::recover_from_descriptor(
            &root,
            &cert,
            &source.ready.descriptor,
            floor,
            floor,
        )?;
        let publisher = DeviceIdentity::generate()?;
        let proposal = db::LocalRecoveryProposal::new(
            scope,
            action,
            shared_admin::random()?,
            &source.ready.proof,
            device.grant().clone(),
            device.keys(),
            ReadKey::new(*publisher.device_id().as_bytes(), shared_admin::random()?)?,
            Zeroizing::new(publisher.secret_bytes()),
        )?;
        let generation = self.repository.generation();
        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let result = self.repository.account_commit(
            generation,
            action,
            db::AccountOperation::StartLocalRecoveryProposal(Box::new(
                db::StoreLocalRecoveryProposal { proposal, wall },
            )),
            &mut || {
                if stop.load(Ordering::Acquire)
                    || clock.load(Ordering::Acquire) > wall
                    || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
                {
                    return Err(db::Error::PolicyRejected(
                        "Direct recovery proposal gate changed",
                    ));
                }
                Ok(())
            },
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        result?;
        self.catalogue_changes.send_replace(());
        Ok(())
    }

    fn proposal_profile_current(&self, endpoint: Id, wall: u64) -> Result<u64> {
        let settings = self.repository.recovery_settings()?;
        ensure!(
            self.local_scope_authorized
                && self.account_network_requested
                && !self.needs_reopen
                && !self.stop.load(Ordering::Acquire)
                && wall >= self.clock_high_water.load(Ordering::Acquire)
                && self
                    .endpoint
                    .as_ref()
                    .is_some_and(|(_, local)| *local.id.as_bytes() == endpoint)
                && self.route.lan().is_none()
                && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly,
            "Восстановление этой связи недоступно"
        );
        Ok(settings.generation)
    }

    fn new_proposal_authority(
        &mut self,
        scope: db::RecoveryScope,
        source: &db::DirectRecoveryProposalSource,
        settings: u64,
        endpoints: (Id, Id),
        hello: ProposeHello,
    ) -> Result<ProposedAuthority> {
        let role = source.ready.proof.role();
        let prior = source.ready.proof.anchor().initial.clone();
        hello.subject(&prior, role)?;
        let (local, remote) = endpoints;
        let mut endpoints = [remote; 2];
        endpoints[role.index()] = local;
        let permitted = self
            .recovery_proposal_permits
            .entry(scope)
            .or_insert_with(|| Arc::new(AtomicBool::new(true)))
            .clone();
        Ok(ProposedAuthority {
            scope,
            settings,
            endpoints,
            hello,
            role,
            prior,
            permitted,
            stopping: self.stop.clone(),
        })
    }

    pub(super) fn admit_restored_proposal(
        &mut self,
        hello: ProposeHello,
        endpoint: Id,
        remote: Id,
        turn: &StreamTurn,
    ) -> Result<ProposedAuthority> {
        turn.check()?;
        let wall = now()?;
        let settings = self.proposal_profile_current(endpoint, wall)?;
        let (scope, source) = self
            .repository
            .direct_recovery_incoming_source(hello.pair, hello.generation, wall)?
            .context("Восстановление этой связи недоступно")?;
        let role = source.ready.proof.role();
        ensure!(
            role != Role::Coordinator || source.outgoing.as_ref().is_none_or(|own| own.request() == hello.request),
            "Координатор уже начал точное восстановление этой связи"
        );
        ensure!(
            hello.role != source.ready.proof.role()
                && source
                    .observed
                    .as_ref()
                    .is_none_or(|observed| observed.request == hello.request),
            "Роль или попытка восстановления изменилась"
        );
        self.new_proposal_authority(scope, &source, settings, (endpoint, remote), hello)
    }

    pub(super) fn begin_restored_proposal_stream(
        &mut self,
        scope: db::RecoveryScope,
        settings: u64,
        endpoint: Id,
        remote: Id,
        challenge: Id,
        turn: &StreamTurn,
    ) -> Result<(ProposeHello, ProposedAuthority)> {
        turn.check()?;
        let wall = now()?;
        ensure!(
            self.proposal_profile_current(endpoint, wall)? == settings,
            "Настройка сетевого поиска изменилась"
        );
        let source = self
            .repository
            .direct_recovery_proposal_source(scope, wall)?
            .context("Подготовка больше недоступна")?;
        let hello = source
            .outgoing
            .as_ref()
            .context("Предложение не подготовлено")?
            .hello(challenge)?;
        ensure!(source.observed.as_ref().is_none_or(|peer| peer.request == hello.request),
            "Ожидается ранее выбранное предложение");
        let authority =
            self.new_proposal_authority(scope, &source, settings, (endpoint, remote), hello)?;
        Ok((hello, authority))
    }

    fn proposal_turn(
        &self,
        authority: &ProposedAuthority,
        expected: &Session,
        turn: &StreamTurn,
    ) -> Result<(db::DirectRecoveryProposalSource, u64)> {
        turn.check()?;
        authority.check()?;
        let wall = now()?;
        ensure!(
            self.proposal_profile_current(authority.endpoints[authority.role.index()], wall)?
                == authority.settings
                && expected.subject == authority.subject()?
                && expected.endpoints == authority.endpoints,
            "Сеанс восстановления изменился"
        );
        let source = self
            .repository
            .direct_recovery_proposal_source(authority.scope, wall)?
            .context("Подготовка больше недоступна")?;
        ensure!(
            source.ready.proof.anchor().initial == authority.prior
                && source.ready.proof.role() == authority.role
        );
        Ok((source, wall))
    }

    fn proposal_holder(
        source: &db::DirectRecoveryProposalSource,
        authorization: &ProposedAuthority,
        expected: Session,
    ) -> Result<ProposalHolder> {
        let role = authorization.role;
        let floor = authorization.prior.floors[role.index()];
        let holder = if let Some(keys) = &source.retained_keys {
            LocalScopedDevice::resume(source.ready.proof.verified_grant(role)?, keys)?
        } else {
            let outgoing = source
                .outgoing
                .as_ref()
                .context("Требуется явное действие восстановленного устройства")?;
            LocalScopedDevice::resume(outgoing.grant()?, &outgoing.keys())?
        };
        Ok(authorization.hello.prove_holder(
            &authorization.prior,
            expected,
            holder.grant(),
            &holder.keys().signing(),
            floor,
        )?)
    }

    pub(super) fn prove_restored_proposal(
        &mut self,
        auth: &ProposedAuthority,
        expected: Session,
        turn: &StreamTurn,
    ) -> Result<ProposalHolder> {
        let (source, _) = self.proposal_turn(auth, &expected, turn)?;
        Self::proposal_holder(&source, auth, expected)
    }

    pub(super) fn confirm_proposal_peer(
        &mut self,
        auth: &ProposedAuthority,
        expected: Session,
        peer: ProposalHolder,
        turn: &StreamTurn,
    ) -> Result<(ProposalHolder, Id)> {
        let (source, wall) = self.proposal_turn(auth, &expected, turn)?;
        self.retain_candidate(auth, &source, &expected, &peer, wall, turn)?;
        let proof = Self::proposal_holder(&source, auth, expected)?;
        let own = db::RecoveryPeerCandidate {
            request: auth.hello.request,
            prior: auth.prior.clone(),
            role: auth.role,
            successor: proof.grant.clone(),
        };
        Ok((proof, own.display_digest()?))
    }

    pub(super) fn retain_restored_proposal(
        &mut self,
        auth: &ProposedAuthority,
        expected: Session,
        peer: ProposalHolder,
        turn: &StreamTurn,
    ) -> Result<Id> {
        let (source, wall) = self.proposal_turn(auth, &expected, turn)?;
        self.retain_candidate(auth, &source, &expected, &peer, wall, turn)
    }

    fn retain_candidate(
        &mut self,
        auth: &ProposedAuthority,
        source: &db::DirectRecoveryProposalSource,
        local: &Session,
        peer: &ProposalHolder,
        wall: u64,
        turn: &StreamTurn,
    ) -> Result<Id> {
        let role = if auth.role == Role::Coordinator {
            Role::Partner
        } else {
            Role::Coordinator
        };
        let session = Session {
            subject: auth.hello.subject(&auth.prior, role)?,
            ..local.clone()
        };
        auth.hello
            .verify_holder(&auth.prior, &session, peer, auth.prior.floors[role.index()])?;
        let candidate = db::RecoveryPeerCandidate {
            request: auth.hello.request,
            prior: auth.prior.clone(),
            role,
            successor: peer.grant.clone(),
        };
        let digest = candidate.display_digest()?;
        if source.observed.as_ref() == Some(&candidate) {
            return Ok(digest);
        }
        let generation = self.repository.generation();
        let clock = self.clock_high_water.clone();
        let result = self.repository.account_commit(
            generation,
            shared_admin::random()?,
            db::AccountOperation::StoreRecoveryPeerCandidate(Box::new(
                db::StoreRecoveryPeerCandidate {
                    scope: auth.scope,
                    candidate,
                    settings_generation: auth.settings,
                    wall,
                },
            )),
            &mut || {
                if auth.check().is_err()
                    || turn.check().is_err()
                    || wall < clock.load(Ordering::Acquire)
                    || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
                {
                    return Err(db::Error::PolicyRejected(
                        "Direct recovery proposal gate changed",
                    ));
                }
                Ok(())
            },
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        result?;
        self.catalogue_changes.send_replace(());
        Ok(digest)
    }
}
