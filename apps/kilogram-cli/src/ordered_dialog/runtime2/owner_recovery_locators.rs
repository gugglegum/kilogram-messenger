//! Ordinary locator convergence after both recovery commit receipts.
//! A rendezvous hint only selects where to run this authenticated exchange.
//! The role-zero fresh provider is installed in phase 1 with no head.epoch
//! yet. Verify that phase against the exact retained Stage lane and selected
//! offer before returning its locator. Requiring head.epoch in phase 1
//! deadlocks ordinary activation. Prefer readback of an existing signed
//! locator from the account loop and retry when it is not present yet.
use super::{Owner2, ReadoutAuthorization};
use crate::ordered_dialog::runtime2::{recovery_readout::StreamTurn, *};
use kilogram_protocol::{
    groups_v1::{Limited, Signed},
    recovery_direct_v1::{BindLocator, Role, Session, Subject},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(in crate::ordered_dialog::runtime2) struct BindReply {
    pub signed: Signed<Session>,
    pub locators: [BindLocator; 2],
    permission: Arc<AtomicBool>,
    not_before: u64,
    expires: u64,
}

impl BindReply {
    pub(in crate::ordered_dialog::runtime2) fn check(&self) -> Result<()> {
        ensure!(
            self.permission.load(Ordering::Acquire)
                && (self.not_before..self.expires).contains(&now()?),
            "Маршрут восстановления изменился"
        );
        Ok(())
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn sign_recovery_bind(
        &self,
        slot: u8,
        record: Id,
        local: Session,
        peer: Subject,
        turn: &StreamTurn,
    ) -> Result<(ReadoutAuthorization, Signed<Session>)> {
        turn.check()?;
        let (scope, cutover, outcome) = self.recovery_readout_records(slot)?;
        let stage = outcome.stage().context("Смена устройства не установлена")?;
        let (generation, endpoint, _) = self.recovery_readout_current(scope)?;
        ensure!(
            cutover.intent().prior.pair == record
                && local.endpoints[local.subject.role.index()] == endpoint,
            "Маршрут восстановления изменился"
        );
        let subject = local.subject;
        let signed = stage.sign_bind(&cutover, local, peer)?;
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

    pub(in crate::ordered_dialog::runtime2) fn authorize_recovery_bind_routes(
        &mut self,
        authorization: ReadoutAuthorization,
        local: Session,
        signed_peer: Signed<Session>,
        turn: &StreamTurn,
    ) -> Result<BindReply> {
        turn.check()?;
        self.recovery_locator_context(&authorization, 0)?;
        let (_, cutover, outcome) = self.recovery_readout_records(authorization.slot)?;
        let stage = outcome.stage().context("Смена устройства не установлена")?;
        let subject = if local.subject.role == Role::Coordinator {
            Role::Partner
        } else {
            Role::Coordinator
        };
        let peer = Session {
            subject: Subject {
                role: subject,
                ..local.subject
            },
            ..local.clone()
        };
        ensure!(
            local.subject == authorization.subject
                && local.endpoints[local.subject.role.index()] == authorization.endpoint
        );
        stage.verify_bind_peer(&cutover, &peer, &signed_peer)?;
        let signed = stage.sign_bind(&cutover, local, peer.subject)?;
        let a = self.successor_locator_read(authorization, 0, turn)?;
        let b = self.successor_locator_read(authorization, 1, turn)?;
        let a_fields = wire::ParsedRuntimeLocator2::parse(&a.raw)?;
        let b_fields = wire::ParsedRuntimeLocator2::parse(&b.raw)?;
        let not_before = a_fields
            .fields()
            .not_before
            .max(b_fields.fields().not_before);
        let expires = a_fields.fields().expires.min(b_fields.fields().expires);
        let permission = self
            .recovery_proposal_permits
            .entry(authorization.scope)
            .or_insert_with(|| Arc::new(AtomicBool::new(true)))
            .clone();
        Ok(BindReply {
            signed,
            locators: [a, b],
            permission,
            not_before,
            expires,
        })
    }

    pub(in crate::ordered_dialog::runtime2) fn accept_recovery_bind(
        &mut self,
        authorization: ReadoutAuthorization,
        peer: Session,
        signed: Signed<Session>,
        locators: [BindLocator; 2],
        turn: &StreamTurn,
    ) -> Result<()> {
        turn.check()?;
        let (_, cutover, outcome) = self.recovery_readout_records(authorization.slot)?;
        let stage = outcome.stage().context("Смена устройства не установлена")?;
        stage.verify_bind_peer(&cutover, &peer, &signed)?;
        stage.verify_bind_locators(&cutover, &peer, &locators)?;
        // Verify both exact current ordinary permissions before updating either.
        for locator in &locators {
            self.check_successor_locator(authorization, &peer, locator, turn)?;
        }
        for locator in locators {
            self.successor_locator_accept(authorization, &peer, locator, turn)?;
        }
        Ok(())
    }

    fn recovery_locator_context(
        &mut self,
        authorization: &ReadoutAuthorization,
        lane: u8,
    ) -> Result<(u8, db::RuntimeSnapshot, u64)> {
        ensure!(lane < 2, "Номер линии восстановления изменился");
        let (scope, cutover, outcome) = self.recovery_readout_records(authorization.slot)?;
        let (generation, endpoint, wall) = self.recovery_readout_current(scope)?;
        ensure!(
            scope == authorization.scope
                && generation == authorization.generation
                && endpoint == authorization.endpoint
                && cutover.local_subject()? == authorization.subject
                && cutover.phase() == db::DirectRecoveryPhase::BothCommitted,
            "Переход устройства ещё не подтверждён обеими сторонами"
        );
        let stage = outcome.stage().context("Смена устройства не установлена")?;
        let c = db::scoped_context_at(authorization.slot * 2 + lane)
            .context("Линия восстановления недоступна")?;
        let (snapshot, authority) = self.require(c, false)?;
        authority.check_time(&snapshot, wall)?;
        let index = usize::from(lane);
        let exact_epoch = snapshot.head.epoch == Some(cutover.intent().next_epochs[index]);
        let exact_initial = snapshot.head.phase == 1
            && snapshot.head.role == 0
            && snapshot.head.epoch.is_none()
            && stage.initial_offer_matches(lane, &snapshot.selection.offer)?;
        ensure!(
            snapshot.head.context == cutover.intent().prior.lanes[usize::from(lane)]
                && (exact_epoch || exact_initial)
                && usize::from(snapshot.head.role) == authorization.subject.role.index(),
            "Линия или эпоха восстановления изменились"
        );
        Ok((c, snapshot, wall))
    }

    pub(in crate::ordered_dialog::runtime2) fn successor_locator_read(
        &mut self,
        authorization: ReadoutAuthorization,
        lane: u8,
        turn: &StreamTurn,
    ) -> Result<BindLocator> {
        turn.check()?;
        let (c, _, _) = self.recovery_locator_context(&authorization, lane)?;
        let (instance, address) = self
            .endpoint
            .clone()
            .context("Устройство пока недоступно")?;
        // The ordinary account loop normally publishes this already.
        // Reuse a still-current locator; do not increment its revision on
        // every recovery retry while the address and consent are unchanged.
        ensure!(
            !self.locator_needs_rotation(c, instance, &address)?,
            "Маршрут пока не опубликован"
        );
        let raw = self.export_locator(c, instance, &address)?;
        Ok(BindLocator {
            subject: authorization.subject,
            lane,
            raw: Limited::new(raw)?,
        })
    }

    fn check_successor_locator(
        &mut self,
        authorization: ReadoutAuthorization,
        peer: &Session,
        locator: &BindLocator,
        turn: &StreamTurn,
    ) -> Result<(u8, db::RuntimeSnapshot, u64, u64)> {
        turn.check()?;
        let (c, snapshot, wall) = self.recovery_locator_context(&authorization, locator.lane)?;
        let (_, selected, _) = self.recovery_readout_records(authorization.slot)?;
        ensure!(
            selected.local_subject()? == authorization.subject
                && locator.subject == peer.subject
                && locator.subject.request == authorization.subject.request
                && locator.subject.intent == authorization.subject.intent
                && locator.subject.generation == authorization.subject.generation
                && locator.subject.role != authorization.subject.role,
            "Квитанция относится к другой смене устройства"
        );
        let parsed = wire::ParsedRuntimeLocator2::parse(&locator.raw)?;
        ensure!(
            parsed.fields().endpoint == peer.endpoints[peer.subject.role.index()],
            "Маршрут относится к другому устройству"
        );
        // This re-verifies signature, ordinary lane and scoped peer
        // credentials. Use the existing monotonic locator writer with a
        // recovery-specific final check for a cancelled/expired read.
        let current = self.current(&snapshot, wall)?;
        parsed.verify(
            snapshot.head.context,
            &current.peers[usize::from(1 - snapshot.head.role)],
            &current.peers[usize::from(snapshot.head.role)],
        )?;
        Self::check_peer_locator_revision(&snapshot, &parsed)?;
        ensure!((parsed.fields().not_before..parsed.fields().expires).contains(&wall));
        self.route.remote(&parsed)?;
        let expires = parsed.fields().expires;
        Ok((c, snapshot, wall, expires))
    }

    fn successor_locator_accept(
        &mut self,
        authorization: ReadoutAuthorization,
        peer: &Session,
        locator: BindLocator,
        turn: &StreamTurn,
    ) -> Result<()> {
        let (c, snapshot, wall, expires) =
            self.check_successor_locator(authorization, peer, &locator, turn)?;
        let raw = locator.raw.to_vec();
        if snapshot.spec.peer_locator.as_ref() != Some(&raw) {
            turn.check()?;
            ensure!(
                !self.stop.load(Ordering::Acquire),
                "Восстановление остановлено"
            );
            // Integrate with Purpose2 so its final commit also checks turn,
            // rather than adding an unchecked route writer.
            self.commit_peer_locator(
                &snapshot,
                c,
                raw,
                wall,
                owner::Purpose2::RecoveryLocator {
                    turn: turn.clone(),
                    expires,
                },
            )?;
            self.invalidate_context(c);
            self.catalogue_changes.send_replace(());
        }
        Ok(())
    }
}
