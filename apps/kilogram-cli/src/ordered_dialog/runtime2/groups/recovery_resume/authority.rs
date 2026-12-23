//! Admission is repeated before local effects and before releasing the
//! corresponding authenticated response. The retired reader is read-only.
use super::*;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Eq, PartialEq)]
pub(in crate::ordered_dialog::runtime2) struct RoomResumeAuthority {
    pub(super) scope: db::RecoveryScope,
    pub generation: u64,
    pub(super) side: recovery::Side,
    pub(super) members: [recovery::Membership; 2],
    pub(super) endpoints: [Id; 2],
    pub selected: recovery::SessionBinding,
    pub(super) terminal_only: bool,
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn admit_room_resume(
        &mut self, hello: &recovery::ResumeHello, side: recovery::Side, expected: Option<db::RecoveryScope>,
        endpoint: Id, peer: Id, turn: &StreamTurn,
    ) -> Result<RoomResumeAuthority> {
        turn.check()?;
        let wall = now()?;
        let settings = self.repository.recovery_settings()?;
        ensure!(self.endpoint.as_ref().is_some_and(|(_, local)| local.id.as_bytes() == &endpoint));
        let mut endpoints = [peer; 2];
        endpoints[side.index()] = endpoint;
        let (scope, members, selected, terminal_only) = match &hello.peer {
            recovery::CutPeer::Reader(reader) => {
                match self.admit_room_reader(reader, side, expected, endpoint, peer, turn) {
                    Ok(known) => (known.scope, known.members, hello.reader_session(known.selected)?, false),
                    Err(error) if side == recovery::Side::Holder
                        && matches!(hello.turn, recovery::ResumeTurn::Readback | recovery::ResumeTurn::Confirm) => {
                        if let Some(exact) = self.admit_retired_reader_receipt(hello, reader, settings.generation, wall, turn)? {
                            exact
                        } else { return Err(error); }
                    }
                    Err(error) => return Err(error),
                }
            }
            recovery::CutPeer::Creator { room, creator, holder, decision, .. } => {
                let pinned = if side == recovery::Side::Holder {
                    let active = self.repository.active_creator_continuation(*room)?.context("Действующий издатель недоступен")?;
                    active.prior.clone()
                } else {
                    self.repository.room_recovery_pinned_policy(*room)?.context("Прежний хранитель недоступен")?
                };
                let old = &pinned.policy.data;
                let leaf = if side == recovery::Side::Holder { old.creator } else { old.holder };
                let scope = db::RecoveryScope::Room { room: *room, leaf, revision: old.revision };
                let current = self.resume_context(scope, settings.generation, wall, turn)?;
                let pinned_holder = current.policy.exact_member(old.holder)?;
                let change = current.record.creator_history.transition_to(current.cutover.holder_stage.data.head)
                    .context("Прежний переход издателя недоступен")?;
                ensure!(change.after == current.record.creator() && change.decision == *decision
                    && current.decision == *decision && *creator == current.cutover.proof.leaf().data.id && *holder == pinned_holder.leaf);
                let (selected, publisher) = current.policy.check_resume_broker_session(hello, &current.cutover, current.decision)?;
                let roles = [publisher, pinned_holder];
                ensure!(current.own == roles[side.index()].leaf && roles.iter().all(|member| {
                    current.record.roster.iter().any(|row| row.data.id == member.leaf && row.data.peer.device == member.device
                        && row.data.peer.certificate == member.floor.digest && &row.data.peer.account == member.floor.authority.as_bytes())
                }), "Участники канала изменились");
                (scope, roles, selected, false)
            }
        };
        ensure!(expected.is_none_or(|value| value == scope) && settings.allows(scope));
        Ok(RoomResumeAuthority { scope, generation: settings.generation, side, members, endpoints, selected, terminal_only })
    }

    fn admit_retired_reader_receipt(
        &mut self, hello: &recovery::ResumeHello, reader: &recovery::ReaderHello, generation: u64, wall: u64, turn: &StreamTurn,
    ) -> Result<Option<(db::RecoveryScope, [recovery::Membership; 2], recovery::SessionBinding, bool)>> {
        let Some(known) = self.repository.room_resume_holder_receipt(reader.room, reader.reader)? else { return Ok(None); };
        let request = &known.envelope.offer.request.data;
        let selected = match hello.turn {
            recovery::ResumeTurn::Readback => recovery::resume_readback_selection(request.request)?,
            recovery::ResumeTurn::Confirm => known.receipt.confirmations[2].data.selection()?,
            _ => return Ok(None),
        };
        if hello.selected != selected || request.recorded_head != reader.retained {
            return Ok(None);
        }
        let scope = known.scope;
        let current = self.resume_context(scope, generation, wall, turn)?;
        let holder = current.policy.exact_member(reader.holder)?;
        let old_reader = current.policy.exact_member(reader.reader)?;
        ensure!(holder.leaf == current.own && current.decision == request.prior_decision
            && current.record.roster.contains(known.envelope.offer.successor.leaf())
            && current.record.head.epoch >= known.envelope.publisher_stage.data.head.epoch
            && (known.installed..known.receipt_until).contains(&wall), "Сохранённый результат уже недоступен");
        let route = self.repository.room_recovery_live_route(reader.room, reader.reader)?.context("Прежний маршрут читателя недоступен")?;
        let [Some(a), Some(b)] = route.confirmed.each_ref().map(Option::as_ref) else { anyhow::bail!("Прежний маршрут не подтверждён"); };
        let selected = current.policy.check_reader_hello(reader, route.pair.each_ref(), [a, b])?;
        Ok(Some((scope, [holder, old_reader], hello.reader_session(selected)?, true)))
    }

    pub(super) fn current_room_resume(&mut self, hello: &recovery::ResumeHello, known: &RoomResumeAuthority, turn: &StreamTurn) -> Result<()> {
        let side = known.side.index();
        let current = self.admit_room_resume(hello, known.side, Some(known.scope), known.endpoints[side], known.endpoints[1-side], turn)?;
        ensure!(&current == known, "Граница возвращения в канал изменилась");
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn sign_room_resume(
        &mut self, hello: &recovery::ResumeHello, known: &RoomResumeAuthority,
        claim: recovery::SessionProof, turn: &StreamTurn,
    ) -> Result<(Signed<recovery::SessionProof>, Arc<AtomicBool>)> {
        self.current_room_resume(hello, known, turn)?;
        ensure!(claim.side == known.side && claim.selected == known.selected && claim.endpoints == known.endpoints);
        let signer = self.group_signer(known.selected.room)?;
        let signed = claim.sign(&signer, known.members[claim.side.index()])?;
        Ok((signed, self.room_resume_permit(known.scope)))
    }

    pub(in crate::ordered_dialog::runtime2) fn verify_room_resume(
        &mut self, hello: &recovery::ResumeHello, known: &RoomResumeAuthority,
        claim: recovery::SessionProof, proof: &Signed<recovery::SessionProof>, turn: &StreamTurn,
    ) -> Result<()> {
        self.current_room_resume(hello, known, turn)?;
        ensure!(claim.side != known.side && claim.selected == known.selected && claim.endpoints == known.endpoints);
        Ok(claim.verify(proof, known.members[claim.side.index()])?)
    }

    pub(super) fn room_resume_permit(&mut self, scope: db::RecoveryScope) -> Arc<AtomicBool> {
        self.recovery_proposal_permits.entry(scope).or_insert_with(|| Arc::new(AtomicBool::new(true))).clone()
    }
}
