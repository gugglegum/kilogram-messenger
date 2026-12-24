//! Owner half of the recovery ALPN readback. The stream computes the actual
//! exporter. The Owner resolves the selected stage and applies a peer receipt
//! only after verifying the fresh challenge proof on that same stream.
use super::*;
use crate::ordered_dialog::runtime2::owner::Owner2;
use kilogram_protocol::{
    groups_v1::Signed,
    recovery_direct_v1::{ReadOutcomeHello, ReadOutcomeReply, Session, Subject},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy)]
pub(in crate::ordered_dialog::runtime2) struct ReadoutAuthorization {
    scope: db::RecoveryScope,
    slot: u8,
    pub subject: Subject,
    provisional: bool,
    generation: u64,
    endpoint: Id,
}

pub(in crate::ordered_dialog::runtime2) struct LiveReadout {
    pub reply: ReadOutcomeReply,
    permission: Arc<AtomicBool>,
}

impl LiveReadout {
    pub(in crate::ordered_dialog::runtime2) fn check(&self) -> Result<()> {
        ensure!(self.permission.load(Ordering::Acquire), "Согласие изменилось");
        Ok(())
    }
}

impl Owner2 {
    fn recovery_readout_records(
        &self,
        slot: u8,
    ) -> Result<(
        db::RecoveryScope,
        db::DirectRecoveryCutover,
        db::DirectRecoveryOutcomeStorage,
    )> {
        let cutover = self
            .repository
            .direct_recovery_cutover(slot)?
            .context("Решение о восстановлении недоступно")?;
        let stage = self
            .repository
            .direct_recovery_outcome(slot)?
            .context("Подготовка восстановления недоступна")?;
        let prior = &cutover.intent().prior;
        Ok((
            db::RecoveryScope::Direct {
                slot,
                pair: prior.pair,
                generation: prior.generation,
            },
            cutover,
            stage,
        ))
    }

    fn recovery_readout_current(&self, scope: db::RecoveryScope) -> Result<(u64, Id, u64)> {
        let wall = now()?;
        let endpoint = self.recovery_readout_endpoint(wall)?;
        let generation = self.repository.recovery_settings()?.generation;
        self.repository.check_direct_recovery_readback(scope, wall)?;
        Ok((generation, endpoint, wall))
    }

    fn recovery_readout_endpoint(&self, wall: u64) -> Result<Id> {
        ensure!(
            self.local_scope_authorized
                && !hooks::load()?.authority_read_failure
                && self.account_network_requested
                && !self.needs_reopen
                && !self.stop.load(Ordering::Acquire)
                && self.route.lan().is_none()
                && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
                && wall >= self.clock_high_water.load(Ordering::Acquire),
            "Решение о восстановлении больше недоступно"
        );
        let endpoint = self
            .endpoint
            .as_ref()
            .context("Устройство пока недоступно")?
            .1
            .id;
        Ok(*endpoint.as_bytes())
    }

    pub(in crate::ordered_dialog::runtime2) fn admit_recovery_readout(
        &self,
        hello: ReadOutcomeHello,
    ) -> Result<ReadoutAuthorization> {
        for slot in 0..db::contacts::MAX_RELATIONSHIPS as u8 {
            let wall = now()?;
            let Some(stage) = self.repository.direct_recovery_readout(slot, Some(hello.slot), wall)?
            else {
                continue;
            };
            let scope = stage.scope();
            let generation = stage.generation();
            let endpoint = self.recovery_readout_endpoint(wall)?;
            let subject = stage.outcome_subject(&hello)?;
            return Ok(ReadoutAuthorization {
                scope,
                slot,
                subject,
                provisional: false,
                generation,
                endpoint,
            });
        }
        anyhow::bail!("Решение о восстановлении недоступно")
    }

    pub(in crate::ordered_dialog::runtime2) fn complete_recovery_readout(
        &mut self,
        authorization: ReadoutAuthorization,
        local: Session,
        peer_proof: Signed<Session>,
    ) -> Result<LiveReadout> {
        let wall = now()?;
        let stage = self.repository.direct_recovery_readout(authorization.slot, None, wall)?
            .context("Решение о восстановлении недоступно")?;
        let scope = stage.scope();
        let generation = stage.generation();
        let endpoint = self.recovery_readout_endpoint(wall)?;
        ensure!(
            scope == authorization.scope
                && generation == authorization.generation
                && endpoint == authorization.endpoint
                && local.subject == authorization.subject
                && local.endpoints[local.subject.role.index()] == endpoint,
            "Связь или согласие изменились"
        );
        let reply = stage.read_outcome(local, &peer_proof)?;
        let permission = self
            .recovery_proposal_permits
            .entry(scope)
            .or_insert_with(|| Arc::new(AtomicBool::new(true)))
            .clone();
        Ok(LiveReadout { reply, permission })
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_recovery_readout(
        &self,
        slot: u8,
        record: Id,
        local: Session,
        peer: Subject,
    ) -> Result<(ReadoutAuthorization, Signed<Session>)> {
        let wall = now()?;
        let Some(stage) = self.repository.direct_recovery_readout(slot, None, wall)? else {
            let subject = local.subject;
            let (scope, generation, endpoint, signed) = self.sign_provisional_recovery_readout(slot, record, local, peer)?;
            return Ok((ReadoutAuthorization { scope, slot, subject, provisional: true, generation, endpoint }, signed));
        };
        let scope = stage.scope();
        let generation = stage.generation();
        let endpoint = self.recovery_readout_endpoint(wall)?;
        ensure!(
            stage.cutover().intent().prior.pair == record
                && local.endpoints[local.subject.role.index()] == endpoint,
            "Маршрут восстановления изменился"
        );
        let subject = local.subject;
        let signed = stage.sign_outcome_session(local, peer)?;
        Ok((
            ReadoutAuthorization {
                scope,
                slot,
                subject,
                provisional: false,
                generation,
                endpoint,
            },
            signed,
        ))
    }

    pub(in crate::ordered_dialog::runtime2) fn accept_recovery_readout(
        &mut self,
        authorization: ReadoutAuthorization,
        expected: Session,
        outcome: ReadOutcomeReply,
        turn: &super::super::recovery_readout::StreamTurn,
    ) -> Result<()> {
        if authorization.provisional {
            return self.accept_provisional_recovery_readout(authorization.scope, authorization.endpoint,
                authorization.generation, expected, outcome, turn);
        }
        let wall = now()?;
        let stage = self.repository.direct_recovery_readout(authorization.slot, None, wall)?
            .context("Решение о восстановлении недоступно")?;
        let scope = stage.scope();
        let cutover = stage.cutover();
        let generation = stage.generation();
        let endpoint = self.recovery_readout_endpoint(wall)?;
        ensure!(
            endpoint == authorization.endpoint
                && scope == authorization.scope
                && generation == authorization.generation,
            "Связь или согласие изменились"
        );
        stage.accept_outcome_reply(&expected, &outcome)?;
        if let Some(refused) = outcome.refused {
            if matches!(cutover.phase(), db::DirectRecoveryPhase::BothCommitted | db::DirectRecoveryPhase::LocalCommitted)
                || cutover.abort_proof(expected.subject.role) == Some(&refused)
            {
                // A reciprocal stream will return the same retained local
                // commit (or refusal); neither observation rewrites it.
                return Ok(());
            }
            return self.commit_direct_refusal(scope, generation, refused,
                db::DirectRecoveryRefusalSource::VerifiedPeer, wall, shared_admin::random()?, Some(turn));
        }
        if !stage.has_stage() {
            // The compact two-sided and pre-Prepared refusal cases have no
            // writable provider. Only an exact peer refusal above can refine
            // an open terminal record.
            return Ok(());
        }
        if cutover.phase() != db::DirectRecoveryPhase::BothCommitted
            && !matches!(cutover.phase(), db::DirectRecoveryPhase::Aborting | db::DirectRecoveryPhase::Aborted)
            && let Some(signed) = outcome.consent
            && (signed.data.not_before..signed.data.expires).contains(&wall)
            && cutover.consent_for(expected.subject.role).is_none_or(|prior| prior.data.decision < signed.data.decision)
        {
            let stop = self.stop.clone();
            let clock = self.clock_high_water.clone();
            let limit = signed.data.expires;
            let vault = self.repository.generation();
            let result = self.repository.account_commit(vault, shared_admin::random()?,
                db::AccountOperation::RenewStagedDirectRecovery(Box::new(db::RenewStagedDirectConsent {
                    expected_settings: generation,
                    consent: db::DirectRecoveryConsent { scope, slot: authorization.slot, signed, wall },
                })), &mut || {
                    if turn.check().is_err() || stop.load(Ordering::Acquire)
                        || now().map_or(true, |at| at < wall || at < clock.load(Ordering::Acquire) || at >= limit)
                        || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
                    {
                        return Err(db::Error::PolicyRejected("Direct recovery renewal reply no longer current"));
                    }
                    Ok(())
                });
            if self.repository.requires_reopen() { self.needs_reopen = true; self.invalidate(); }
            result?;
            self.catalogue_changes.send_replace(());
        }
        let operation = match (outcome.receipt, outcome.prepared) {
            (Some(receipt), _) if cutover.peer_receipt() == Some(&receipt) => return Ok(()),
            (Some(receipt), prepared) => {
                db::AccountOperation::RecordDirectRecoveryPeerCommit(db::DirectRecoveryPeerCommit {
                    scope,
                    receipt,
                    prepared,
                    wall,
                })
            }
            (None, Some(proof)) if cutover.prepared(proof.data.subject.role) != Some(&proof) => {
                db::AccountOperation::RecordDirectRecoveryPeerPrepared(
                    db::DirectRecoveryPeerPrepared { scope, proof, wall },
                )
            }
            (None, _) => return Ok(()),
        };
        let vault = self.repository.generation();
        let stopping = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let report =
            self.repository
                .account_commit(vault, shared_admin::random()?, operation, &mut || {
                    if turn.check().is_err()
                        || stopping.load(Ordering::Acquire)
                        || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
                        || now().map_or(true, |current| current < wall || current < clock.load(Ordering::Acquire))
                    {
                        return Err(db::Error::PolicyRejected(
                            "Direct recovery readback no longer current",
                        ));
                    }
                    Ok(())
                });
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
        }
        report?;
        self.catalogue_changes.send_replace(());
        Ok(())
    }
}

use super::super::account_rendezvous::{AuthorityStamp, QuiescedInstall, ReadyInstall};
use kilogram_protocol::recovery_route_v1::Use;

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn pending_direct_install(
        &mut self,
        stamp: AuthorityStamp,
    ) -> Result<Option<ReadyInstall>> {
        if !self.local_scope_authorized || !self.recovery_network_stamp_current(stamp)? {
            return Ok(None);
        }
        let wall = now()?;
        for route in self.repository.active_direct_recovery_routes(wall)? {
            if route.purpose != Use::ReadOutcome || route.provisional.is_some() {
                continue;
            }
            let db::RecoveryScope::Direct { slot, .. } = route.scope else {
                continue;
            };
            let (scope, cutover, _) = self.recovery_readout_records(slot)?;
            if scope == route.scope && cutover.local_commit_end(wall)?.is_some() {
                ensure!(!cutover.old_route_overlap(wall));
                return Ok(Some(ReadyInstall {
                    scope,
                    stamp,
                    subject: cutover.local_subject()?,
                }));
            }
        }
        Ok(None)
    }

    pub(in crate::ordered_dialog::runtime2) fn install_direct_after_quiescence(
        &mut self,
        drained: QuiescedInstall,
    ) -> Result<()> {
        let ready = drained.ready();
        if !self.local_scope_authorized || !self.recovery_network_stamp_current(ready.stamp)? {
            return Ok(());
        }
        let db::RecoveryScope::Direct { slot, .. } = ready.scope else {
            return Ok(());
        };
        let (scope, cutover, stage) = self.recovery_readout_records(slot)?;
        if scope != ready.scope || cutover.local_subject()? != ready.subject {
            return Ok(());
        }
        let (_, endpoint, wall) = self.recovery_readout_current(scope)?;
        if endpoint != ready.stamp.endpoint || cutover.old_route_overlap(wall) {
            return Ok(());
        }
        let Some(deadline) = cutover.local_commit_end(wall)? else {
            return Ok(());
        };
        let receipt = stage.stage().context("Подготовка уже завершилась")?
            .local_install_receipt(&cutover, wall)?
            .context("Подготовка локальной смены изменилась")?;
        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let generation = self.repository.generation();
        let operation = db::AccountOperation::CommitDirectRecovery(db::CommitDirectRecovery {
            scope,
            receipt,
            wall,
        });
        let result = self.repository.account_commit(
            generation,
            shared_admin::random()?,
            operation,
            &mut || {
                if stop.load(Ordering::Acquire)
                    || now().map_or(true, |at| {
                        at < wall || at < clock.load(Ordering::Acquire) || at >= deadline
                    })
                    || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
                {
                    return Err(db::Error::PolicyRejected(
                        "Direct recovery install permission changed",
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
        let context = db::scoped_context_at(slot * 2).context("Новые линии не установлены")?;
        let reload = self.refresh_registered_contexts().and_then(|_| {
            self.reload_scoped_device(context)?;
            self.reload_scoped_device(context + 1)
        });
        if let Err(error) = reload {
            self.needs_reopen = true;
            self.invalidate_context(context);
            self.invalidate_context(context + 1);
            return Err(error);
        }
        self.catalogue_changes.send_replace(());
        Ok(())
    }
}

#[path = "owner_recovery_locators.rs"]
mod locators;
#[path = "owner_recovery_early_refusal.rs"]
mod early_refusal;

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn displayed_direct_refusal(
        &self, scope: db::RecoveryScope, settings: u64,
    ) -> Result<(Option<Id>, Option<&'static str>)> {
        let db::RecoveryScope::Direct { slot, pair, generation } = scope else {
            return Ok((None, None));
        };
        let Some(value) = self.repository.direct_recovery_cutover(slot)? else {
            let projection = self.projected_provisional_refusal(scope, settings)?;
            return Ok((projection.map(|(token, _, _, _)| token),
                projection.and_then(|(_, _, _, known)| known.then_some("peer-refused"))));
        };
        if value.intent().prior.pair != pair || value.intent().prior.generation != generation {
            return Ok((None, None));
        }
        let local = value.local_role();
        let remote = if local == kilogram_protocol::recovery_direct_v1::Role::Coordinator {
            kilogram_protocol::recovery_direct_v1::Role::Partner
        } else {
            kilogram_protocol::recovery_direct_v1::Role::Coordinator
        };
        if value.phase() == db::DirectRecoveryPhase::Aborted {
            return Ok((None, Some("both-refused")));
        }
        if value.phase() == db::DirectRecoveryPhase::BothCommitted {
            return Ok((None, None));
        }
        if value.abort_proof(local).is_some() {
            return Ok((None, Some(if value.peer_receipt().is_some() { "peer-committed" } else { "local-refused" })));
        }
        let state = value.abort_proof(remote).map(|_| "peer-refused");
        if !matches!(value.phase(), db::DirectRecoveryPhase::Prepared | db::DirectRecoveryPhase::Aborting)
            || value.peer_receipt().is_some()
            || !self.local_scope_authorized || self.needs_reopen || self.stop.load(Ordering::Acquire)
        {
            return Ok((None, state));
        }
        let prefs = self.repository.recovery_settings()?;
        if prefs.generation != settings || !prefs.permitted(scope) {
            return Ok((None, state));
        }
        let body = kilogram_protocol::groups_v1::encode(&(
            scope, settings, value.local_subject()?, value.consent_for(local), value.abort_proof(remote),
        ), kilogram_protocol::recovery_direct_v1::CONTROL_CAP)?;
        let displayed = kilogram_protocol::groups_v1::digest(b"kg/direct-recovery/display-refusal/v1", &body);
        Ok((Some(displayed), state))
    }

    pub(in crate::ordered_dialog::runtime2) fn refuse_staged_direct(
        &mut self, scope: db::RecoveryScope, settings: u64, displayed: Id, action: Id,
    ) -> Result<()> {
        let db::RecoveryScope::Direct { slot, .. } = scope else { anyhow::bail!("Выбрана другая переписка"); };
        ensure!(self.displayed_direct_refusal(scope, settings)?.0 == Some(displayed), "Решение о восстановлении изменилось");
        if self.repository.direct_recovery_cutover(slot)?.is_none() {
            return self.cancel_provisional_final_direct(scope, settings, displayed, action);
        }
        let (actual, selected, stored) = self.recovery_readout_records(slot)?;
        ensure!(actual == scope);
        let signed = stored.stage().context("Подготовка уже завершилась")?.sign_refusal(&selected)?;
        let wall = now()?;
        self.commit_direct_refusal(scope, settings, signed, db::DirectRecoveryRefusalSource::LocalChoice, wall, action, None)
    }

    fn commit_direct_refusal(
        &mut self,
        scope: db::RecoveryScope,
        settings_generation: u64,
        signed: Signed<kilogram_protocol::recovery_direct_v1::Aborted>,
        source: db::DirectRecoveryRefusalSource,
        wall: u64,
        action: Id,
        turn: Option<&super::super::recovery_readout::StreamTurn>,
    ) -> Result<()> {
        let work = db::AccountOperation::SaveDirectRecoveryRefusal(db::SaveDirectRecoveryRefusal {
            scope, settings_generation, signed, source, wall,
        });
        self.finish_direct_refusal(scope, work, wall, action, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn finish_direct_refusal(
        &mut self, scope: db::RecoveryScope, work: db::AccountOperation, wall: u64, action: Id,
        turn: Option<&super::super::recovery_readout::StreamTurn>,
    ) -> Result<()> {
        ensure!(self.local_scope_authorized && !self.needs_reopen, "Решение о восстановлении недоступно");
        let db::RecoveryScope::Direct { generation: previous, .. } = scope else {
            anyhow::bail!("Выбрана другая переписка");
        };
        // A final gate can refuse this write. A subsequent Owner turn may
        // recreate a permit only if the protected predecessor still allows it.
        self.recovery_route_permits.retain(|route, permit| {
            if route.scope == scope && route.generation == previous {
                permit.revoke();
                false
            } else {
                true
            }
        });
        let stopping = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let vault = self.repository.generation();
        let saved = self.repository.account_commit(vault, action, work, &mut || {
            if stopping.load(Ordering::Acquire) || turn.is_some_and(|stream| stream.check().is_err())
                || now().map_or(true, |current| current < wall || current < clock.load(Ordering::Acquire))
                || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
            {
                return Err(db::Error::PolicyRejected("Direct recovery refusal no longer current"));
            }
            Ok(())
        });
        if self.repository.requires_reopen() { self.needs_reopen = true; self.invalidate(); }
        saved?;
        self.recovery_native_turns.remove(&scope);
        if let Some(permission) = self.recovery_proposal_permits.remove(&scope) {
            permission.store(false, Ordering::Release);
        }
        self.catalogue_changes.send_replace(());
        Ok(())
    }
}
