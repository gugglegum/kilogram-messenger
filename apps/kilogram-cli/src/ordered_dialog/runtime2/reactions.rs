use super::{
    admission::Link2,
    owner::{Owner2, Purpose2},
    *,
};
use db::reactions::{Domain, OwnSlot, RequestOutcome, SetDesired};
use db::reading::{Point, Target};
use kilogram_protocol::{reactions_v1 as reaction, replies_v1 as reply};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Capture {
    scope: Target,
    binding: u64,
    pub(super) command: SetDesired,
    expires: u64,
}

impl Owner2 {
    pub(super) fn reconcile_reaction_projection(&mut self, wall: u64) -> Result<()> {
        if wall < self.reaction_reclaim_due {
            return Ok(());
        }
        self.reaction_reclaim_due = wall.saturating_add(2);
        let (next, stale) = self
            .repository
            .reaction_reclaim_batch(self.reaction_reclaim_cursor)?;
        if let Some(id) = stale {
            let expires = wall
                .checked_add(5)
                .context("Reaction maintenance deadline")?;
            self.commit_reaction_account(
                db::AccountOperation::ReclaimReactionProjection(id),
                expires,
            )?;
        }
        self.reaction_reclaim_cursor = next;
        Ok(())
    }

    pub(super) fn direct_reaction_domain(&self, snapshot: &db::RuntimeSnapshot) -> Result<Domain> {
        let (dialog, epoch) = snapshot
            .head
            .dialog
            .zip(snapshot.head.epoch)
            .context("Переписка недоступна")?;
        Ok(Domain::Direct {
            context: snapshot.head.context,
            dialog,
            epoch,
            certificates: snapshot.spec.certs,
        })
    }

    fn direct_reaction_target(
        &mut self,
        c: u8,
        snapshot: &db::RuntimeSnapshot,
        event: Id,
        version: reply::Version,
    ) -> Result<(OwnSlot, reaction::Position, Point)> {
        let domain = self.direct_reaction_domain(snapshot)?;
        let Domain::Direct { dialog, epoch, .. } = domain else {
            unreachable!("direct reaction domain")
        };
        let target = reply::Reference {
            scope: reply::Scope::Direct { dialog, epoch },
            event,
            version,
        };
        let found = self
            .repository
            .direct_reply_target(c, target, true)?
            .context("Сообщение или его версия недоступны для реакции")?;
        let actor = snapshot.spec.certs[usize::from(snapshot.head.role)];
        Ok((
            OwnSlot {
                domain,
                actor,
                target,
            },
            reaction::Position::Direct {
                role: found.point.role,
                ordinal: found.source_ordinal,
            },
            Point::Direct(found.point),
        ))
    }

    pub(super) fn matches_current_direct_reaction(
        &mut self,
        c: u8,
        snapshot: &db::RuntimeSnapshot,
        intent: reaction::Intent,
    ) -> Result<bool> {
        if intent.audience != self.direct_reaction_domain(snapshot)?.audience()? {
            return Ok(false);
        }
        let Some(found) = self
            .repository
            .direct_reply_target(c, intent.target, true)?
        else {
            return Ok(false);
        };
        Ok(intent.position
            == (reaction::Position::Direct {
                role: found.point.role,
                ordinal: found.source_ordinal,
            }))
    }

    pub(super) fn queue_next_direct_reaction(&mut self, c: u8) -> Result<bool> {
        if self.repository.reactions_layout()?.upgrade.is_none() {
            return Ok(false);
        }
        let snapshot = self.snapshot(c)?;
        if !snapshot.head.active || snapshot.head.blocked.is_some() {
            return Ok(false);
        }
        let domain = self.direct_reaction_domain(&snapshot)?;
        let Some(latest) = self.repository.next_reaction_for_wire(domain)? else {
            return Ok(false);
        };
        if latest.command.slot.domain != domain {
            self.retire_reaction_intent(latest.command.request, latest.command.slot.domain)?;
            return Ok(false);
        }
        let Ok((snapshot, current)) = self.require(c, false) else {
            return Ok(false);
        };
        if self.current_reaction_support(&snapshot, &current).is_err() {
            return Ok(false);
        }
        let command = latest.command;
        if !self.matches_current_direct_reaction(c, &snapshot, command.intent)? {
            self.retire_reaction_intent(command.request, domain)?;
            return Ok(false);
        }
        self.commit(
            &snapshot,
            db::RuntimeOperation::QueueReaction {
                context: c,
                fence: snapshot.fence(now()?),
                request: command.request,
                intent: command.intent,
            },
            Purpose2::Local,
            (0, 0),
        )?;
        Ok(true)
    }

    pub(super) fn capture_reaction(
        &mut self,
        scope: Target,
        binding: u64,
        event: Id,
        version: reply::Version,
        choice: Option<reaction::Choice>,
    ) -> Result<Capture> {
        let (slot, position, point, expires) = self.reaction_subject(scope, event, version)?;
        self.repository.reading_point(scope, binding, point)?;
        let expected = self
            .repository
            .reaction_desired(slot)?
            .map_or(0, |row| row.revision);
        let expiry = now()?
            .checked_add(60)
            .context("Срок выбора реакции")?
            .min(expires);
        let request = shared_admin::random::<16>()?;
        let intent = reaction::Intent {
            target: slot.target,
            position,
            audience: slot.domain.audience()?,
            choice,
        };
        let capture = Capture {
            scope,
            binding,
            command: SetDesired {
                slot,
                request,
                expected,
                intent,
            },
            expires: expiry,
        };
        let wall = now()?;
        self.reaction_captures
            .retain(|entry| entry.scope != scope && entry.expires > wall);
        ensure!(
            self.reaction_captures.len() < 4,
            "Слишком много открытых выборов реакции"
        );
        self.reaction_captures.push(capture);
        Ok(capture)
    }

    pub(super) fn submit_reaction(&mut self, capture: Capture) -> Result<RequestOutcome> {
        if let Some(outcome) = self.reaction_readback(capture.command)? {
            return Ok(outcome);
        }
        let wall = now()?;
        ensure!(
            wall < capture.expires && self.reaction_captures.contains(&capture),
            "Выбор реакции устарел"
        );
        let target = capture.command.slot.target;
        let (slot, position, point, expires) =
            self.reaction_subject(capture.scope, target.event, target.version)?;
        ensure!(
            slot == capture.command.slot && position == capture.command.intent.position,
            "Переписка или версия изменилась"
        );
        self.repository
            .reading_point(capture.scope, capture.binding, point)?;
        self.commit_reaction_account(
            db::AccountOperation::ReactionIntent(capture.command),
            capture.expires.min(expires),
        )?;
        self.reaction_captures.retain(|entry| entry != &capture);
        self.reaction_readback(capture.command)?
            .context("Результат сохранения реакции не получен")
    }

    pub(super) fn reaction_readback(&self, command: SetDesired) -> Result<Option<RequestOutcome>> {
        let outcome = self.repository.reaction_request(command.request)?;
        ensure!(
            outcome.is_none_or(|outcome| outcome.command == command),
            "Идентификатор реакции уже занят"
        );
        Ok(outcome)
    }

    pub(super) fn direct_reaction_status(&mut self, link: &Link2, value: &Value) -> Result<Value> {
        let fields = value.fields(6)?;
        self.check_scope(link.c, fields)?;
        let (snapshot, authority) = self.require(link.c, true)?;
        let lease = self.leases[context_index(link.c)]
            .as_ref()
            .context("Reaction status lease")?;
        ensure!(
            super::group_transfer::supports_reactions(&lease.connection),
            "Reaction status requires its ALPN"
        );
        self.current_reaction_support(&snapshot, &authority)?;
        let domain = self.direct_reaction_domain(&snapshot)?;
        let event = fields[5].fixed()?;
        let request = fields[4].fixed()?;
        let actor = snapshot.spec.certs[usize::from(1 - snapshot.head.role)];
        let code = self
            .repository
            .reaction_effect(event)?
            .filter(|row| row.domain == domain && row.actor == actor && row.request == request)
            .map_or(0, |row| row.effect.code());
        Ok(a(fields.iter().cloned().chain(std::iter::once(u(code)))))
    }

    pub(super) fn direct_reaction_status_query(&mut self, link: &Link2) -> Result<Option<Value>> {
        let c = link.c;
        if !self.leases[context_index(c)]
            .as_ref()
            .is_some_and(|lease| super::group_transfer::supports_reactions(&lease.connection))
        {
            return Ok(None);
        }
        let snapshot = self.snapshot(c)?;
        if !snapshot.head.active {
            return Ok(None);
        }
        let domain = self.direct_reaction_domain(&snapshot)?;
        let Some((request, event)) = self.repository.pending_direct_reaction_status(domain)? else {
            return Ok(None);
        };
        let Ok((snapshot, authority)) = self.require(c, true) else {
            return Ok(None);
        };
        if self
            .current_reaction_support(&snapshot, &authority)
            .is_err()
        {
            return Ok(None);
        }
        let selected = self.selected(&snapshot)?;
        let mut fields = super::network::scope(&selected)?;
        fields.extend([b(request), b(event)]);
        Ok(Some(a(fields)))
    }

    pub(super) fn accept_direct_reaction_status(
        &mut self,
        link: &Link2,
        query: &Value,
        response: &Value,
    ) -> Result<()> {
        let c = link.c;
        let fields = response.fields(7)?;
        ensure!(
            query.fields(6)? == &fields[..6],
            "Reaction status response differs"
        );
        self.check_scope(c, fields)?;
        let (snapshot, authority) = self.require(c, true)?;
        let expires = self.current_reaction_support(&snapshot, &authority)?;
        let domain = self.direct_reaction_domain(&snapshot)?;
        let peer = snapshot.spec.certs[usize::from(1 - snapshot.head.role)];
        let code = fields[6].uint()?;
        let effect = reaction::Effect::from_code(code);
        ensure!(code == 0 || effect.is_some(), "Unknown reaction effect");
        self.commit_reaction_account(
            db::AccountOperation::RecordDirectReactionResult(db::reactions::DirectResult {
                domain,
                request: fields[4].fixed()?,
                event: fields[5].fixed()?,
                peer,
                effect,
            }),
            expires,
        )
    }

    pub(super) fn reaction_summary(
        &mut self,
        scope: Target,
        binding: u64,
        event: Id,
        version: reply::Version,
    ) -> Result<db::reactions::Summary> {
        if self.repository.reactions_layout()?.upgrade.is_none() {
            return Ok(Default::default());
        }
        let Target::Direct(context) = scope else {
            return self.room_reaction_summary(scope, binding, event, version);
        };
        let c = self.repository.resolve_context(context)?.ordinal();
        let snapshot = self.snapshot(c)?;
        let (own, _, point) = self.direct_reaction_target(c, &snapshot, event, version)?;
        self.repository.reading_point(scope, binding, point)?;
        let can_choose = self.require(c, false).is_ok_and(|(current, permission)| {
            current.head.active && self.current_reaction_support(&current, &permission).is_ok()
        });
        self.project_reaction(own, &snapshot.spec.certs, can_choose, false)
    }

    pub(super) fn project_reaction(
        &self,
        own: OwnSlot,
        actors: &[Id],
        can_choose: bool,
        private: bool,
    ) -> Result<db::reactions::Summary> {
        let totals = self.repository.reaction_totals(own, actors)?;
        let desired = self.repository.reaction_desired(own)?;
        let own_choice = match desired {
            Some(desired) => desired.command.intent.choice,
            None => self.repository.reaction_choice(own)?,
        };
        let (confirmed, not_applied) = desired.map_or((0, 0), |row| {
            row.effects
                .iter()
                .flatten()
                .fold((0, 0), |(confirmed, not_applied), peer| {
                    if peer.effect == reaction::Effect::Applied {
                        (confirmed + 1, not_applied)
                    } else {
                        (confirmed, not_applied + 1)
                    }
                })
        });
        Ok(db::reactions::Summary {
            totals,
            own: own_choice,
            delivery: desired.map(|row| row.state),
            can_choose,
            private,
            confirmed,
            not_applied,
        })
    }

    fn reaction_subject(
        &mut self,
        scope: Target,
        event: Id,
        version: reply::Version,
    ) -> Result<(OwnSlot, reaction::Position, Point, u64)> {
        ensure!(
            self.repository.reactions_layout()?.upgrade.is_some(),
            "Хранилище реакций ещё не готово"
        );
        match scope {
            Target::Direct(context) => {
                let c = self.repository.resolve_context(context)?.ordinal();
                let (snapshot, authority) = self.require(c, false)?;
                ensure!(snapshot.head.active, "Переписка недоступна");
                let expires = self.current_reaction_support(&snapshot, &authority)?;
                let (slot, position, point) =
                    self.direct_reaction_target(c, &snapshot, event, version)?;
                Ok((slot, position, point, expires))
            }
            Target::Room(room) => self.room_reaction_subject(room, event, version),
        }
    }

    pub(super) fn retire_reaction_intent(
        &mut self,
        request: [u8; 16],
        domain: Domain,
    ) -> Result<()> {
        self.commit_reaction_account(
            db::AccountOperation::RetireReactionIntent { request, domain },
            u64::MAX,
        )
    }

    fn commit_reaction_account(&mut self, op: db::AccountOperation, expires: u64) -> Result<()> {
        let generation = self.repository.generation();
        let mut gate = || {
            if self.stop.load(Ordering::Acquire) {
                return Err(db::Error::PolicyRejected("OwnerStopped"));
            }
            if hooks::load().map_or(true, |schedule| schedule.authority_read_failure) {
                return Err(db::Error::PolicyRejected("AuthorityReadFailure"));
            }
            let wall = now().map_err(|_| db::Error::PolicyRejected("ClockBlocked"))?;
            if wall < self.clock_high_water.load(Ordering::Acquire) || wall >= expires {
                return Err(db::Error::PolicyRejected("ClockBlocked/ConsentExpired"));
            }
            Ok(())
        };
        let result =
            self.repository
                .account_commit(generation, shared_admin::random()?, op, &mut gate);
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
        }
        result?;
        Ok(())
    }
}
