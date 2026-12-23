//! Bounded transient introductions owned by the active room holder.
//! A Probe never alters membership. The issuer validates the same claim on
//! its own turn and the claimant proves their role again on its fresh stream.
use super::*;
use kilogram_protocol::recovery_room_v1 as recovery;
use std::collections::BTreeMap;

const CAPACITY: usize = db::groups::RECORD_LIMIT;
const MAX_WAIT: u64 = 120;

#[derive(Default)]
pub(in crate::ordered_dialog::runtime2) struct PendingLostMemberIntroductions {
    rooms: BTreeMap<Id, PendingLostMemberIntroduction>,
}

#[derive(Clone)]
pub(in crate::ordered_dialog::runtime2) struct PendingLostMemberIntroduction {
    pub scope: db::RecoveryScope,
    pub generation: u64,
    pub issuer: Id,
    pub policy: Id,
    pub claim: Signed<recovery::LostMemberClaim>,
    pub until: u64,
    pub endpoint: Option<Signed<recovery::LostMemberIssuerAddress>>,
}

impl PendingLostMemberIntroduction {
    pub(super) fn same_claim(&self, next: &Self) -> bool {
        let current = &self.claim.data;
        let next_claim = &next.claim.data;
        self.scope == next.scope && self.generation == next.generation
            && self.issuer == next.issuer && self.policy == next.policy
            && current.subject.room == next_claim.subject.room
            && current.subject.previous == next_claim.subject.previous
            && current.subject.request == next_claim.subject.request
            && current.grant == next_claim.grant
    }

    fn room(&self) -> Id { self.claim.data.subject.room }

    fn current(&self, wall: u64) -> bool { wall < self.until }
}

impl PendingLostMemberIntroductions {
    pub fn clear(&mut self) { self.rooms.clear(); }
    pub fn revoke(&mut self, changed: Id) { self.rooms.remove(&changed); }

    pub fn observe(
        &mut self, scope: db::RecoveryScope, generation: u64, issuer: Id, policy: Id,
        claim: Signed<recovery::LostMemberClaim>, wall: u64,
    ) -> Result<PendingLostMemberIntroduction> {
        self.rooms.retain(|_, entry| entry.current(wall));
        let db::RecoveryScope::Room { room, .. } = scope else { anyhow::bail!("Выбрана другая комната"); };
        ensure!(room == claim.data.subject.room && policy == claim.data.subject.policy && issuer != [0; 32]);
        let mut next = PendingLostMemberIntroduction {
            scope, generation, issuer, policy, claim, until: wall.checked_add(MAX_WAIT).context("Срок знакомства с издателем")?,
            endpoint: None,
        };
        if let Some(known) = self.rooms.get(&room) {
            ensure!(known.same_claim(&next), "Другое возвращение уже ожидает ответ комнаты");
            // Fresh challenges prove the new stream. The short signed issuer
            // address names the stable request, current grant and room, so a
            // validated answer need not be obtained again for those challenges.
            next.until = known.until;
            next.endpoint = known.endpoint.as_ref()
                .filter(|value| (value.data.issued..value.data.expires).contains(&wall))
                .cloned();
        } else {
            ensure!(self.rooms.len() < CAPACITY, "Слишком много комнат ожидают ответа");
        }
        self.rooms.insert(room, next.clone());
        Ok(next)
    }

    pub fn lookup(&self, scope: db::RecoveryScope, generation: u64, wall: u64)
        -> Option<PendingLostMemberIntroduction>
    {
        let db::RecoveryScope::Room { room, .. } = scope else { return None; };
        self.rooms.get(&room)
            .filter(|entry| entry.scope == scope && entry.generation == generation && entry.current(wall)
                && entry.endpoint.as_ref().is_none_or(|value| !(value.data.issued..value.data.expires).contains(&wall)))
            .cloned()
    }

    pub fn retain_issuer_reply(
        &mut self, asked: &PendingLostMemberIntroduction,
        endpoint: Signed<recovery::LostMemberIssuerAddress>, wall: u64,
    ) -> Result<()> {
        let known = self.rooms.get_mut(&asked.room()).context("Запрос знакомства больше не выбран")?;
        ensure!(known.same_claim(asked) && known.until == asked.until && known.current(wall)
            && (endpoint.data.issued..endpoint.data.expires).contains(&wall)
            && endpoint.data.policy == known.policy && endpoint.data.room == known.room()
            && endpoint.data.previous == known.claim.data.subject.previous
            && endpoint.data.request == known.claim.data.subject.request,
            "Запрос знакомства изменился");
        if let Some(current) = &known.endpoint && (current.data.issued..current.data.expires).contains(&wall) {
            ensure!(current == &endpoint, "Получены разные ответы издателя");
        }
        known.endpoint = Some(endpoint);
        Ok(())
    }
}
