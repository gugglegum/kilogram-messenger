//! Include as a child of owner_recovery_proposal so the same exact current
//! scoped stream checks remain the only entry to review exchange.
use super::*;
use kilogram_protocol::{groups_v1::Signed, recovery_direct_v1::RehearsalVote};

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn approve_recovery_review(
        &mut self,
        scope: db::RecoveryScope,
        settings_generation: u64,
        displayed: Id,
        action: Id,
    ) -> Result<()> {
        let wall = now()?;
        let (_, endpoint) = self
            .endpoint
            .as_ref()
            .context("Устройство пока недоступно")?;
        ensure!(
            self.proposal_profile_current(*endpoint.id.as_bytes(), wall)? == settings_generation,
            "Разрешение восстановления этой связи изменилось"
        );
        let source = self
            .repository
            .direct_recovery_proposal_source(scope, wall)?
            .context("Подготовленная связь недоступна")?;
        let basis = source
            .review_basis()?
            .context("Собеседник ещё не подтверждён")?;
        let db::RecoveryScope::Direct { slot, .. } = scope else {
            anyhow::bail!("Выбрана другая связь");
        };
        let retained = self.repository.direct_recovery_review(slot)?;
        if let Some(retained) = &retained {
            ensure!(
                retained.review == basis.review,
                "Сохранено другое подтверждение"
            );
            if retained.own_current(wall) {
                ensure!(
                    basis.review.displayed(retained.own.signed.data.decision)? == displayed,
                    "Показанная смена устройства изменилась"
                );
                return Ok(());
            }
        }
        let decision = if let Some(retained) = &retained {
            ensure!(
                wall >= retained.own.signed.data.expires,
                "Время подтверждения изменилось"
            );
            retained
                .own
                .signed
                .data
                .decision
                .checked_add(1)
                .context("Версия подтверждения исчерпана")?
        } else {
            1
        };
        ensure!(
            basis.review.displayed(decision)? == displayed,
            "Показанная смена устройства изменилась"
        );
        let keys = source
            .retained_keys
            .or_else(|| {
                source
                    .outgoing
                    .as_ref()
                    .map(db::LocalRecoveryProposal::keys)
            })
            .context("Ключ текущей подготовки недоступен")?;
        // The restored candidate keeps its already protected direction. The
        // surviving participant creates an independent direction at approval.
        let (direction, publisher) = if let Some(retained) = retained {
            (retained.own.direction.clone(), retained.publisher())
        } else if let Some(proposal) = source.outgoing {
            proposal.next_publication()
        } else {
            let publisher = DeviceIdentity::generate()?;
            let key = ReadKey::new(*publisher.device_id().as_bytes(), shared_admin::random()?)?;
            (key, Zeroizing::new(publisher.secret_bytes()))
        };
        let signed = basis.review.vote(
            basis.role,
            &basis.grants[basis.role.index()],
            &keys.signing(),
            &direction,
            wall,
            decision,
        )?;
        let vote = db::VotedRecoveryDirection { signed, direction };
        let expiry = vote.signed.data.expires;
        self.store_recovery_review(
            action,
            db::EditDirectRecoveryReview {
                scope,
                settings_generation,
                wall,
                action: db::DirectRecoveryReviewEdit::Approve {
                    displayed,
                    record: db::StoredDirectRecoveryReview::new(basis.review, vote, publisher),
                },
            },
            expiry,
            None,
        )
    }

    fn store_recovery_review(
        &mut self,
        action: Id,
        edit: db::EditDirectRecoveryReview,
        expires: u64,
        turn: Option<&StreamTurn>,
    ) -> Result<()> {
        ensure!(action != [0; 32]);
        let generation = self.repository.generation();
        let authorized = self.local_scope_authorized;
        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let wall = edit.wall;
        let result = self.repository.account_commit(
            generation,
            action,
            db::AccountOperation::EditDirectRecoveryReview(Box::new(edit)),
            &mut || {
                if stop.load(Ordering::Acquire)
                    || now().map_or(true, |at| {
                        at < wall || at < clock.load(Ordering::Acquire) || at >= expires
                    })
                    || !authorized
                    || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
                    || turn.is_some_and(|turn| turn.check().is_err())
                {
                    return Err(db::Error::PolicyRejected(
                        "Direct recovery rehearsal no longer current",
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

    pub(in crate::ordered_dialog::runtime2) fn recovery_review_vote(
        &self,
        auth: &ProposedAuthority,
        expected: &Session,
        turn: &StreamTurn,
    ) -> Result<Option<Signed<RehearsalVote>>> {
        let (source, wall) = self.proposal_turn(auth, expected, turn)?;
        let db::RecoveryScope::Direct { slot, .. } = auth.scope else {
            return Ok(None);
        };
        let Some(stored) = self.repository.direct_recovery_review(slot)? else {
            return Ok(None);
        };
        let basis = source
            .review_basis()?
            .context("Подтверждена другая смена")?;
        ensure!(stored.review == basis.review);
        if wall >= stored.own.signed.data.expires {
            return Ok(None);
        }
        basis.review.check_vote(
            basis.role,
            &basis.grants[basis.role.index()],
            &stored.own.signed,
            wall,
        )?;
        Ok(Some(stored.own.signed.clone()))
    }

    /// To send a direction, both local choices must already exist, and
    /// the authenticated counterpart must have signed the same review.
    pub(in crate::ordered_dialog::runtime2) fn recovery_direction_to_send(
        &self,
        auth: &ProposedAuthority,
        session: &Session,
        peer_vote: &Signed<RehearsalVote>,
        turn: &StreamTurn,
    ) -> Result<Option<db::VotedRecoveryDirection>> {
        let Some(local_vote) = self.recovery_review_vote(auth, session, turn)? else {
            return Ok(None);
        };
        let (source, wall) = self.proposal_turn(auth, session, turn)?;
        let basis = source
            .review_basis()?
            .context("Подтверждена другая смена")?;
        let peer_role = if basis.role == Role::Coordinator {
            Role::Partner
        } else {
            Role::Coordinator
        };
        basis
            .review
            .check_vote(peer_role, &basis.grants[peer_role.index()], peer_vote, wall)?;
        let db::RecoveryScope::Direct { slot, .. } = auth.scope else {
            return Ok(None);
        };
        let current = self
            .repository
            .direct_recovery_review(slot)?
            .context("Решение больше недоступно")?;
        ensure!(current.own.signed == local_vote && current.review == basis.review);
        Ok(Some(current.own.clone()))
    }

    /// Use the same stream authority after its holder proof has been verified
    /// and retained. The exchanged signatures fix the exact direction keys.
    pub(in crate::ordered_dialog::runtime2) fn retain_recovery_direction(
        &mut self,
        auth: &ProposedAuthority,
        session: &Session,
        sent_vote: &Signed<RehearsalVote>,
        peer_direction: db::VotedRecoveryDirection,
        turn: &StreamTurn,
    ) -> Result<db::VotedRecoveryDirection> {
        let current = self
            .recovery_direction_to_send(auth, session, &peer_direction.signed, turn)?
            .context("Текущее подтверждение подготовки недоступно")?;
        ensure!(
            &current.signed == sent_vote,
            "Подготовка изменилась во время обмена"
        );
        let db::RecoveryScope::Direct { slot, .. } = auth.scope else {
            anyhow::bail!("Выбрана другая связь");
        };
        let stored = self
            .repository
            .direct_recovery_review(slot)?
            .context("Решение больше недоступно")?;
        if stored.peer.as_ref() == Some(&peer_direction) {
            return Ok(current);
        }
        let wall = now()?;
        let expires = current
            .signed
            .data
            .expires
            .min(peer_direction.signed.data.expires);
        self.store_recovery_review(
            shared_admin::random()?,
            db::EditDirectRecoveryReview {
                scope: auth.scope,
                settings_generation: auth.settings,
                wall,
                action: db::DirectRecoveryReviewEdit::Peer(peer_direction),
            },
            expires,
            Some(turn),
        )?;
        Ok(current)
    }
}
