//! This module will live under the Owner recovery-proposal boundary.
//! The membership and consent used to prepare a native provider are exact.
use super::*;
use kilogram_protocol::{
    groups_v1::Signed,
    recovery_direct_v1::{NativeOpening, Opened, RehearsalHello, RehearsalStatus, Review},
};

#[derive(Clone)]
pub(in crate::ordered_dialog::runtime2) struct NativeAuthority {
    scope: db::RecoveryScope,
    review: Review,
    settings: u64,
    role: Role,
    endpoints: [Id; 2],
    not_before: u64,
    expires: u64,
    permit: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl NativeAuthority {
    pub(in crate::ordered_dialog::runtime2) fn subject(
        &self,
    ) -> Result<kilogram_protocol::recovery_direct_v1::Subject> {
        Ok(self.review.session_subject(self.role)?)
    }

    pub(in crate::ordered_dialog::runtime2) fn check(&self) -> Result<()> {
        ensure!(
            self.permit.load(Ordering::Acquire)
                && !self.stop.load(Ordering::Acquire)
                && (self.not_before..self.expires).contains(&now()?),
            "Подготовка связи остановлена"
        );
        Ok(())
    }
}

struct Current {
    source: db::DirectRecoveryProposalSource,
    review: db::StoredDirectRecoveryReview,
    basis: db::DirectRecoveryReviewBasis,
    keys: db::ScopedPairKeys,
    wall: u64,
    slot: u8,
}

impl Current {
    fn remote(&self) -> Role {
        if self.basis.role == Role::Coordinator {
            Role::Partner
        } else {
            Role::Coordinator
        }
    }

    fn peer_session(&self, local: &Session) -> Result<Session> {
        Ok(Session {
            subject: self.basis.review.session_subject(self.remote())?,
            ..local.clone()
        })
    }

    fn votes(
        &self,
    ) -> Result<
        [&kilogram_protocol::groups_v1::Signed<
            kilogram_protocol::recovery_direct_v1::RehearsalVote,
        >; 2],
    > {
        let peer = self
            .review
            .peer
            .as_ref()
            .context("Новое направление собеседника ещё не сохранено")?;
        Ok(if self.basis.role == Role::Coordinator {
            [&self.review.own.signed, &peer.signed]
        } else {
            [&peer.signed, &self.review.own.signed]
        })
    }

    fn expires(&self) -> Result<u64> {
        let [a, b] = self.votes()?;
        Ok(a.data.expires.min(b.data.expires))
    }

    fn verify_peer_status(
        &self,
        current: &Session,
        signed: &Signed<RehearsalStatus>,
    ) -> Result<()> {
        Ok(self.basis.review.verify_rehearsal_status(
            &self.peer_session(current)?,
            signed,
            &self.basis.grants[self.remote().index()],
        )?)
    }
}

impl Owner2 {
    fn current_native_rehearsal(&self, scope: db::RecoveryScope, wall: u64) -> Result<Current> {
        let db::RecoveryScope::Direct { slot, .. } = scope else {
            anyhow::bail!("Выбрана другая связь");
        };
        let source = self
            .repository
            .direct_recovery_proposal_source(scope, wall)?
            .context("Подготовка связи недоступна")?;
        let basis = source
            .review_basis()?
            .context("Собеседник ещё не подтверждён")?;
        let review = self
            .repository
            .direct_recovery_review(slot)?
            .context("Подготовка ещё не подтверждена")?;
        ensure!(
            review.review == basis.review && review.paired_current(wall),
            "Сначала подтвердите подготовку у обеих сторон"
        );
        let keys = source
            .retained_keys
            .as_ref()
            .cloned()
            .or_else(|| {
                source
                    .outgoing
                    .as_ref()
                    .map(db::LocalRecoveryProposal::keys)
            })
            .context("Контекстный ключ недоступен")?;
        Ok(Current {
            source,
            review,
            basis,
            keys,
            wall,
            slot,
        })
    }

    fn exact_rehearsal_turn(
        &self,
        authority: &NativeAuthority,
        session: &Session,
        turn: &StreamTurn,
    ) -> Result<Current> {
        turn.check()?;
        authority.check()?;
        let wall = now()?;
        let local = authority.endpoints[authority.role.index()];
        ensure!(
            self.proposal_profile_current(local, wall)? == authority.settings
                && session.subject == authority.subject()?
                && session.endpoints == authority.endpoints
                && self
                    .recovery_native_turns
                    .get(&authority.scope)
                    .is_some_and(|known| known.same_turn(turn)),
            "Сеанс подготовки изменился"
        );
        let current = self.current_native_rehearsal(authority.scope, wall)?;
        ensure!(current.basis.review == authority.review && current.basis.role == authority.role);
        Ok(current)
    }

    fn native_authority(
        &mut self,
        current: Current,
        scope: db::RecoveryScope,
        settings: u64,
        local: Id,
        peer: Id,
        turn: &StreamTurn,
    ) -> Result<NativeAuthority> {
        ensure!(
            self.recovery_native_turns
                .get(&scope)
                .is_none_or(|known| known.check().is_err()),
            "Подготовка этой связи уже идёт"
        );
        self.recovery_native_turns
            .retain(|_, known| known.check().is_ok());
        self.recovery_native_turns.insert(scope, turn.clone());
        let role = current.basis.role;
        let [first, second] = current.votes()?;
        let not_before = first.data.not_before.max(second.data.not_before);
        let expires = first.data.expires.min(second.data.expires);
        let mut endpoints = [peer; 2];
        endpoints[role.index()] = local;
        let permit = self
            .recovery_proposal_permits
            .entry(scope)
            .or_insert_with(|| Arc::new(AtomicBool::new(true)))
            .clone();
        Ok(NativeAuthority {
            scope,
            settings,
            review: current.basis.review,
            role,
            endpoints,
            not_before,
            expires,
            permit,
            stop: self.stop.clone(),
        })
    }

    pub(in crate::ordered_dialog::runtime2) fn begin_native_rehearsal(
        &mut self,
        scope: db::RecoveryScope,
        settings: u64,
        local: Id,
        peer: Id,
        challenge: Id,
        turn: &StreamTurn,
    ) -> Result<(RehearsalHello, NativeAuthority)> {
        turn.check()?;
        let wall = now()?;
        ensure!(self.proposal_profile_current(local, wall)? == settings);
        let current = self.current_native_rehearsal(scope, wall)?;
        ensure!(
            current
                .source
                .outgoing
                .as_ref()
                .is_some_and(|proposal| proposal.request() == current.basis.review.request),
            "Инициатор подготовки изменился"
        );
        let pair = current.basis.review.prior.pair;
        let auth = self.native_authority(current, scope, settings, local, peer, turn)?;
        Ok((
            RehearsalHello {
                pair,
                subject: auth.subject()?,
                challenge,
            },
            auth,
        ))
    }

    pub(in crate::ordered_dialog::runtime2) fn admit_native_rehearsal(
        &mut self,
        hello: RehearsalHello,
        local: Id,
        peer: Id,
        turn: &StreamTurn,
    ) -> Result<NativeAuthority> {
        turn.check()?;
        let wall = now()?;
        let settings = self.proposal_profile_current(local, wall)?;
        let (scope, _) = self
            .repository
            .direct_recovery_incoming_source(hello.pair, hello.subject.generation, wall)?
            .context("Подготовка связи недоступна")?;
        let current = self.current_native_rehearsal(scope, wall)?;
        current
            .basis
            .review
            .check_rehearsal_hello(&hello, current.remote())?;
        ensure!(
            current
                .source
                .outgoing
                .as_ref()
                .is_none_or(|proposal| proposal.request() != hello.subject.request),
            "Подготовка уже начата местным устройством"
        );
        self.native_authority(current, scope, settings, local, peer, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn native_rehearsal_status(
        &self,
        auth: &NativeAuthority,
        session: Session,
        turn: &StreamTurn,
    ) -> Result<Signed<RehearsalStatus>> {
        let current = self.exact_rehearsal_turn(auth, &session, turn)?;
        let prior = self.repository.direct_native_checkpoint(current.slot)?;
        let opening = prior
            .as_ref()
            .map(|saved| saved.opening.digest())
            .transpose()?;
        let paired = prior.is_some_and(|saved| saved.approved.iter().all(Option::is_some));
        Ok(current.basis.review.sign_rehearsal_status(
            RehearsalStatus {
                session,
                opening,
                paired,
            },
            &current.basis.grants[auth.role.index()],
            &current.keys.signing(),
        )?)
    }

    fn store_native_rehearsal(
        &mut self,
        auth: &NativeAuthority,
        current: &Current,
        previous: Option<Id>,
        value: db::DirectNativeCheckpoint,
        empty_peer: Option<Signed<RehearsalStatus>>,
        turn: &StreamTurn,
    ) -> Result<()> {
        turn.check()?;
        auth.check()?;
        let expires = current.expires()?;
        self.commit_native_checkpoint(
            shared_admin::random()?,
            db::SaveDirectNativeCheckpoint {
                scope: auth.scope, expected: previous, settings_generation: auth.settings,
                wall: current.wall, value, empty_peer,
            },
            expires,
            || { turn.check()?; auth.check() },
        )
    }

    fn commit_native_checkpoint(
        &mut self,
        action: Id,
        edit: db::SaveDirectNativeCheckpoint,
        expires: u64,
        current: impl Fn() -> Result<()>,
    ) -> Result<()> {
        ensure!(action != [0; 32] && self.local_scope_authorized, "Подготовка связи недоступна");
        let clock = self.clock_high_water.clone();
        let stop = self.stop.clone();
        let generation = self.repository.generation();
        let wall = edit.wall;
        let operation = db::AccountOperation::SaveDirectNativeCheckpoint(Box::new(edit));
        let result = self.repository.account_commit(generation, action, operation, &mut || {
            if stop.load(Ordering::Acquire)
                || current().is_err()
                || now().map_or(true, |at| at < wall || at < clock.load(Ordering::Acquire) || at >= expires)
                || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
            {
                return Err(db::Error::PolicyRejected("Direct recovery rehearsal permission changed"));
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

    pub(in crate::ordered_dialog::runtime2) fn propose_native_opening(
        &mut self,
        auth: &NativeAuthority,
        session: Session,
        peer: Signed<RehearsalStatus>,
        turn: &StreamTurn,
    ) -> Result<(Signed<RehearsalStatus>, NativeOpening, Signed<Opened>)> {
        let current = self.exact_rehearsal_turn(auth, &session, turn)?;
        current.verify_peer_status(&session, &peer)?;
        let prior = self.repository.direct_native_checkpoint(current.slot)?;
        let old_digest = prior
            .as_ref()
            .map(|saved| saved.opening.digest())
            .transpose()?;
        let reuse = old_digest.is_some() && old_digest == peer.data.opening;
        let (opening, own) = if reuse {
            let saved = prior
                .as_ref()
                .context("Сохранённая подготовка недоступна")?;
            (
                saved.opening.clone(),
                saved.approved[auth.role.index()]
                    .clone()
                    .context("Сохранённое подтверждение недоступно")?,
            )
        } else {
            ensure!(
                peer.data.opening.is_none()
                    && prior
                        .as_ref()
                        .is_none_or(|saved| saved.approved[current.remote().index()].is_none()
                            && saved.round.is_empty()),
                "Сохранена другая подготовка устройства"
            );
            let votes = current.votes()?;
            let opening = NativeOpening::from_session(&current.basis.review, &session, votes)?;
            let own = opening.agree(
                &current.basis.review,
                &session,
                votes,
                &current.keys.signing(),
                &current.basis.grants[auth.role.index()],
                current.wall,
            )?;
            let mut approved = [None, None];
            approved[auth.role.index()] = Some(own.clone());
            let expected = prior
                .as_ref()
                .map(db::DirectNativeCheckpoint::stamp)
                .transpose()?;
            let rebase = prior.as_ref().map(|_| peer);
            self.store_native_rehearsal(
                auth,
                &current,
                expected,
                db::DirectNativeCheckpoint {
                    opening: opening.clone(),
                    approved,
                    agreed_epochs: None,
                    final_readout: None,
                    round: Vec::new(),
                },
                rebase,
                turn,
            )?;
            (opening, own)
        };
        let status = self.native_rehearsal_status(auth, session, turn)?;
        Ok((status, opening, own))
    }

    pub(in crate::ordered_dialog::runtime2) fn retain_native_opening(
        &mut self,
        auth: &NativeAuthority,
        session: Session,
        sent_status: Signed<RehearsalStatus>,
        peer_status: Signed<RehearsalStatus>,
        opening: NativeOpening,
        opened: Signed<Opened>,
        turn: &StreamTurn,
    ) -> Result<(Signed<Opened>, NativeOpening)> {
        let current = self.exact_rehearsal_turn(auth, &session, turn)?;
        current.verify_peer_status(&session, &peer_status)?;
        ensure!(
            peer_status.data.opening == Some(opening.digest()?)
                && sent_status == self.native_rehearsal_status(auth, session.clone(), turn)?,
            "Подготовка связи изменилась во время обмена"
        );
        let remote = current.remote();
        opening.verify_opened(
            &current.basis.review,
            &opened,
            remote,
            &current.basis.grants[remote.index()],
        )?;
        let prior = self.repository.direct_native_checkpoint(current.slot)?;
        let expected = prior
            .as_ref()
            .map(db::DirectNativeCheckpoint::stamp)
            .transpose()?;
        let mut saved = if let Some(prior) = prior {
            ensure!(
                prior.opening == opening,
                "Сохранена другая подготовка устройства"
            );
            prior
        } else {
            let votes = current.votes()?;
            let own = opening.agree(
                &current.basis.review,
                &session,
                votes,
                &current.keys.signing(),
                &current.basis.grants[auth.role.index()],
                current.wall,
            )?;
            let mut approved = [None, None];
            approved[auth.role.index()] = Some(own);
            db::DirectNativeCheckpoint {
                opening: opening.clone(),
                approved,
                agreed_epochs: None,
                final_readout: None,
                round: Vec::new(),
            }
        };
        let own = saved.approved[auth.role.index()]
            .clone()
            .context("Локальная подготовка недоступна")?;
        if saved.approved[remote.index()].as_ref() != Some(&opened) {
            ensure!(
                saved.approved[remote.index()].is_none(),
                "Сохранено другое подтверждение собеседника"
            );
            saved.approved[remote.index()] = Some(opened);
            self.store_native_rehearsal(auth, &current, expected, saved, None, turn)?;
        }
        Ok((own, opening))
    }

    pub(in crate::ordered_dialog::runtime2) fn confirm_native_opening(
        &mut self,
        auth: &NativeAuthority,
        session: Session,
        opening: NativeOpening,
        peer: Signed<Opened>,
        turn: &StreamTurn,
    ) -> Result<()> {
        let current = self.exact_rehearsal_turn(auth, &session, turn)?;
        let mut saved = self
            .repository
            .direct_native_checkpoint(current.slot)?
            .context("Локальная подготовка недоступна")?;
        ensure!(
            saved.opening == opening,
            "Подготовка связи изменилась во время обмена"
        );
        let remote = current.remote();
        opening.verify_opened(
            &current.basis.review,
            &peer,
            remote,
            &current.basis.grants[remote.index()],
        )?;
        if saved.approved[remote.index()].as_ref() != Some(&peer) {
            ensure!(
                saved.approved[remote.index()].is_none(),
                "Сохранено другое подтверждение собеседника"
            );
            let expected = Some(saved.stamp()?);
            saved.approved[remote.index()] = Some(peer);
            self.store_native_rehearsal(auth, &current, expected, saved, None, turn)?;
        }
        Ok(())
    }
}

#[path = "owner_recovery_native_lanes.rs"]
mod lanes;
pub(in crate::ordered_dialog::runtime2) use lanes::FinalChoice;
