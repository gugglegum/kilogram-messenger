use super::*;
use crate::ordered_dialog::runtime2::scoped_rooms::{BindPhase, PendingBind, RoomIdentity, verify_ancestor};
use group::scoped::{CarrierBinding, CarrierIntent, CarrierLeaf};

fn admitted<'a>(record: &Record, state: &'a RoomIdentity, ids: [Id; 2]) -> Result<[CarrierLeaf<'a>; 2]> {
    let kind = record.kind()?;
    let creator = record.creator();
    let room = record.id();
    Ok([state.proof(ids[0])?.carrier_leaf(kind, room, creator)?,
        state.proof(ids[1])?.carrier_leaf(kind, room, creator)?])
}

fn capture(record: &Record, state: &RoomIdentity, contact: db::contacts::ContextRef,
    credentials: [&wire::RootVerifiedCredential; 2], member: Id, target: Id, head: Head,
    request: [u8; 16], expires: u64,
) -> Result<CarrierIntent> {
    let kind = record.kind()?;
    let creator = record.creator();
    ensure!(record.phase == Phase::Active && record.local.as_ref() == Some(state.local())
        && (member == state.local().data.id || target == state.local().data.id), "Комната или локальный участник изменились");
    verify_ancestor(record, head)?;
    state.verify_roster(kind, record.id(), creator, &record.roster)?;
    let leaves = admitted(record, state, [member, target])?;
    Ok(CarrierIntent::capture_admitted(record.id(), kind, creator, head, leaves.each_ref(),
        contact.context, credentials, request, expires)?)
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn propose_scoped_bind(
        &mut self, id: Id, head: Head, target: Id, context: u8,
    ) -> Result<()> {
        ensure!(db::scoped_context_index(context).is_some() && context % 2 == 0,
            "Выберите подтверждённую контекстную переписку");
        let record = self.group_record_exact(id, head)?;
        let (snapshot, authority) = self.require(context, false)?;
        let reference = snapshot.context_ref.context("Переписка изменилась")?;
        let wall = now()?;
        let permission = authority.consent.interval().1;
        let mut work = self.group_protect(id)?;
        let state = work.scoped_identity_mut().context("Контекстная комната недоступна")?;
        let max_expiry = wall.checked_add(group::DELIVERY_TTL).context("Срок привязки")?;
        let member = state.local().data.id;
        let expires = permission.min(max_expiry);
        ensure!(expires > wall, "Разрешение для переписки истекло");
        ensure!(state.pending_bind().is_none_or(|pending| wall >= pending.expires || matches!(pending.phase, BindPhase::Installed)),
            "Завершите предыдущее подтверждение связи");
        let intent = capture(&record, state, reference, authority.peers.each_ref(), member, target,
            head, shared_admin::random()?, expires)?;
        let offer = CarrierBinding::sign(&intent, &state.signer()?)?;
        state.set_bind(Some(PendingBind {
            contact: reference, member, target, offer,
            expires: expires.min(wall.saturating_add(group::INVITATION_TTL)), phase: BindPhase::Offered,
        }));
        self.store_scoped_bind(record, work, wall, expires)
    }

    pub(in crate::ordered_dialog::runtime2) fn confirm_scoped_bind(
        &mut self, id: Id, head: Head, request: [u8; 16],
    ) -> Result<()> {
        let record = self.group_record_exact(id, head)?;
        let kind = record.kind()?;
        let creator = record.creator();
        let mut work = self.group_protect(id)?;
        let state = work.scoped_identity_mut().context("Контекстная комната недоступна")?;
        let mut pending = state.pending_bind().context("Предложение связи больше недоступно")?.clone();
        let wall = now()?;
        ensure!(pending.offer.data.request == request && wall < pending.expires, "Предложение связи изменилось");
        if matches!(pending.phase, BindPhase::Accepted(_)) {
            return Ok(());
        }
        ensure!(matches!(pending.phase, BindPhase::Received) && pending.target == state.local().data.id,
            "Предложение связи изменилось");
        let context = self.repository.resolve_context(pending.contact)?.ordinal();
        let (_, authority) = self.require(context, false)?;
        let captured = capture(&record, state, pending.contact, authority.peers.each_ref(),
            pending.member, pending.target, pending.offer.data.head, request, pending.offer.data.expires)?;
        ensure!(captured == pending.offer.data, "Предложение связи изменилось");
        let approval = CarrierBinding::sign(&captured, &state.signer()?)?;
        let leaves = admitted(&record, state, [pending.member, pending.target])?;
        let binding = CarrierBinding::verify_admitted([pending.offer.clone(), approval], &captured,
            leaves.each_ref(), creator, wall)?;
        ensure!(captured.kind == kind.into(), "Контекст комнаты изменился");
        state.replace_carrier(pending.contact, pending.member, binding.clone())?;
        pending.phase = BindPhase::Accepted(binding);
        state.set_bind(Some(pending));
        self.store_scoped_bind(record, work, wall, captured.expires.min(authority.consent.interval().1))
    }

    pub(super) fn receive_scoped_bind(
        &mut self, id: Id, head: Head, contact: db::contacts::ContextRef,
        credentials: [&wire::RootVerifiedCredential; 2], control: Control, wall: u64,
    ) -> Result<Option<Control>> {
        let record = self.repository.group_record(id)?.context("Unknown scoped room")?;
        ensure!(record.phase == Phase::Active, "Room does not accept carrier changes");
        let creator = record.creator();
        let mut work = self.group_protect(id)?;
        let state = work.scoped_identity_mut().context("Expected scoped room")?;
        let local = state.local().data.id;
        let expires = match control {
            Control::BindOffer { member, target, signed } => {
                ensure!(target == local && signed.data.head == head && wall < signed.data.expires
                    && signed.data.expires.saturating_sub(wall) <= group::DELIVERY_TTL, "Carrier offer target or expiry");
                let intent = capture(&record, state, contact, credentials, member, target, head, signed.data.request, signed.data.expires)?;
                ensure!(intent == signed.data, "Carrier offer does not match the confirmed scope");
                let leaves = admitted(&record, state, [member, target])?;
                CarrierBinding::verify_admitted_signer(&signed, &leaves[0], creator)?;
                if let Some(known) = state.pending_bind().filter(|pending| wall < pending.expires) {
                    if known.offer == signed && known.contact == contact {
                        return Ok(None);
                    }
                    ensure!(matches!(known.phase, BindPhase::Installed), "Another room carrier is being confirmed");
                }
                let expires = signed.data.expires;
                state.set_bind(Some(PendingBind {
                    contact, member, target, offer: signed,
                    expires: expires.min(wall.saturating_add(group::INVITATION_TTL)), phase: BindPhase::Received,
                }));
                expires
            }
            Control::BindAccepted { member, target, binding } => {
                let mut pending = state.pending_bind().context("Carrier acceptance was never proposed here")?.clone();
                ensure!(pending.member == member && pending.target == target && member == local && pending.contact == contact
                    && wall < pending.expires && binding.intent() == &pending.offer.data && pending.offer.data.head == head,
                    "Carrier acceptance changed");
                let captured = capture(&record, state, contact, credentials, member, target, head,
                    pending.offer.data.request, pending.offer.data.expires)?;
                ensure!(captured == *binding.intent(), "Carrier acceptance changed");
                let leaves = admitted(&record, state, [member, target])?;
                binding.check_admitted(leaves.each_ref(), creator, wall)?;
                if matches!(pending.phase, BindPhase::Installed) {
                    return Ok(None);
                }
                ensure!(matches!(pending.phase, BindPhase::Offered), "Unexpected carrier acceptance");
                state.replace_carrier(contact, target, binding)?;
                pending.phase = BindPhase::Installed;
                state.set_bind(Some(pending));
                captured.expires
            }
            Control::BindInstalled { request } => {
                ensure!(state.has_binding(contact, request, head, wall), "Carrier completion changed");
                if let Some(pending) = state.pending_bind().filter(|pending| pending.contact == contact
                    && pending.offer.data.request == request && pending.offer.data.head == head
                    && matches!(pending.phase, BindPhase::Accepted(_)))
                {
                    let expires = pending.offer.data.expires;
                    state.set_bind(None);
                    self.store_scoped_bind(record, work, wall, expires)?;
                }
                return Ok(Some(Control::BindFinalized { request }));
            }
            Control::BindFinalized { request } => {
                let Some(pending) = state.pending_bind().filter(|pending| pending.contact == contact
                    && pending.offer.data.request == request && pending.offer.data.head == head
                    && matches!(pending.phase, BindPhase::Installed))
                else { return Ok(None); };
                let expires = pending.offer.data.expires;
                state.set_bind(None);
                expires
            }
            _ => anyhow::bail!("Expected private carrier operation"),
        };
        self.store_scoped_bind(record, work, wall, expires)?;
        Ok(None)
    }

    fn store_scoped_bind(&mut self, record: Record, work: WorkingMls, wall: u64, expires: u64) -> Result<()> {
        let mut change = Change::edit(record)?;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        change.publication_gate = Some(PublicationGate {
            generation: self.repository.generation(), not_before: wall, expires,
        });
        self.save_group(change)
    }
}
