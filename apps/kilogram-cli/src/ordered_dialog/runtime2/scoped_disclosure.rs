use super::{owner::Owner2, *};
use db::{DisclosureDirection as Direction, DisclosureOperation as Operation};
use kilogram_protocol::groups_v1::{Head, Id as RoomId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Selector {
    Direct { target: db::contacts::ContextRef },
    Room { room: RoomId, head: Head, leaf: RoomId },
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Frame {
    Offer(Box<wire::ScopedLinkOffer>),
    Receipt { offer: Id, confirmation: wire::ScopedLinkReceipt },
}

struct Available {
    context: Id,
    credential: wire::RootVerifiedCredential,
    signer: kilogram_identity::DeviceIdentity,
}

impl Owner2 {
    fn disclosure_identity(&mut self, selector: &Selector) -> Result<Available> {
        match selector {
            Selector::Direct { target } => {
                let context = self.repository.resolve_context(*target)?.ordinal();
                let (snapshot, authority) = self.require(context, false)?;
                let own = usize::from(snapshot.head.role);
                ensure!(snapshot.head.active && snapshot.context_ref == Some(*target), "Переписка изменилась");
                Ok(Available { context: target.context, credential: authority.peers[own].clone(),
                    signer: kilogram_identity::DeviceIdentity::from_secret_bytes(self.context_device(context)?.secret_bytes()) })
            }
            Selector::Room { room, head, leaf } => {
                let record = self.group_record_exact(*room, *head)?;
                self.group_self_for(&record)?;
                let state = self.scoped_room_for(&record)?.context("Комната использует прежнее удостоверение")?;
                ensure!(record.phase == db::groups::Phase::Active && state.local().data.id == *leaf,
                    "Удостоверение комнаты изменилось");
                let grant = state.proof(*leaf)?.verify(record.kind()?, *room, record.genesis.data.creator)?;
                Ok(Available { context: *room, credential: wire::RootVerifiedCredential::from_scoped(&grant)?,
                    signer: state.signer()? })
            }
        }
    }

    fn disclosure_carrier(&mut self, c: u8, direction: Direction) -> Result<(db::contacts::ContextRef, [wire::RootVerifiedCredential; 2], u64)> {
        ensure!(db::scoped_context_index(c).is_some() && c % 2 == 0, "Выберите текущую контекстную переписку");
        let (snapshot, policy) = self.require(c, false)?;
        ensure!(snapshot.head.active, "Переписка ещё открывается");
        let context = snapshot.context_ref.context("Переписка изменилась")?;
        let own = usize::from(snapshot.head.role);
        let order = match direction {
            Direction::Sent => [own, 1 - own],
            Direction::Received => [1 - own, own],
        };
        Ok((context, order.map(|role| policy.peers[role].clone()), policy.consent.interval().1))
    }

    pub(super) fn capture_disclosure(&mut self, c: u8, choices: &[Selector; 2], request: [u8; 16]) -> Result<wire::ScopedLinkIntent> {
        let (contact, carrier, deadline) = self.disclosure_carrier(c, Direction::Sent)?;
        let [first, second] = [self.disclosure_identity(&choices[0])?, self.disclosure_identity(&choices[1])?];
        let wall = now()?;
        Ok(wire::ScopedLinkIntent {
            disclosed: [wire::ScopedLinkPin::from_credential(first.context, &first.credential)?,
                wire::ScopedLinkPin::from_credential(second.context, &second.credential)?],
            from: wire::ScopedLinkPin::from_credential(contact.context, &carrier[0])?,
            recipient: wire::ScopedLinkPin::from_credential(contact.context, &carrier[1])?,
            request, purpose: wire::ScopedLinkPurpose::ConfirmCorrespondence,
            expires: deadline.min(wall.checked_add(wire::SCOPED_LINK_TTL).context("Срок раскрытия")?),
        })
    }

    pub(super) fn send_disclosure(&mut self, c: u8, choices: &[Selector; 2], captured: wire::ScopedLinkIntent) -> Result<Id> {
        let (context, carrier, deadline) = self.disclosure_carrier(c, Direction::Sent)?;
        let [first, second] = [self.disclosure_identity(&choices[0])?, self.disclosure_identity(&choices[1])?];
        let wall = now()?;
        ensure!(captured.disclosed == [wire::ScopedLinkPin::from_credential(first.context, &first.credential)?,
                wire::ScopedLinkPin::from_credential(second.context, &second.credential)?]
            && captured.expires <= deadline, "Показанные удостоверения изменились");
        let offer = wire::ScopedLinkOffer::sign(captured, [&first.signer, &second.signer],
            [&first.credential, &second.credential], carrier.each_ref(), wall)?;
        let reference = offer.reference()?;
        self.store_disclosure(context, Direction::Sent, Operation::Offer(Box::new(offer)), wall, deadline)?;
        Ok(reference)
    }

    pub(super) fn confirm_disclosure(&mut self, c: u8, selected: Id) -> Result<()> {
        let (context, carrier, deadline) = self.disclosure_carrier(c, Direction::Received)?;
        let value = self.repository.scoped_disclosure(context, Direction::Received)?.context("Предложение связи недоступно")?;
        ensure!(value.offer.reference()? == selected, "Показанное предложение изменилось");
        if value.receipt.is_some() {
            return Ok(());
        }
        let wall = now()?;
        let receipt = wire::ScopedLinkReceipt::sign(&value.offer, self.context_device(c)?, carrier.each_ref(), wall)?;
        self.store_disclosure(context, Direction::Received, Operation::Confirm { offer: selected, receipt }, wall,
            deadline.min(value.offer.intent().expires))
    }

    pub(super) fn disclosure_view(&self, context: db::contacts::ContextRef) -> Result<Value> {
        let wall = now()?;
        let view = |direction| -> Result<Value> {
            let Some(record) = self.repository.scoped_disclosure(context, direction)? else { return Ok(Value::Null); };
            let offer = record.offer.intent();
            Ok(json!({"id":hex(&record.offer.reference()?),"identities":offer.disclosed,
                "sender":offer.from,"recipient":offer.recipient,"expired":wall >= offer.expires,
                "confirmed":record.receipt.is_some()}))
        };
        Ok(json!({"sent":view(Direction::Sent)?,"received":view(Direction::Received)?}))
    }

    pub(in crate::ordered_dialog::runtime2) fn outgoing_disclosure(&mut self, c: u8) -> Result<Option<Frame>> {
        if db::scoped_context_index(c).is_none() {
            return Ok(None);
        }
        let (context, _, _) = self.disclosure_carrier(c, Direction::Sent)?;
        let wall = now()?;
        let pending = self.repository.scoped_disclosure(context, Direction::Sent)?.filter(|record|
            record.receipt.is_none() && wall < record.offer.intent().expires);
        let confirmation = self.repository.scoped_disclosure(context, Direction::Received)?.filter(|record|
            record.receipt.is_some() && wall < record.offer.intent().expires);
        let offer = pending.map(|record| Frame::Offer(Box::new(record.offer)));
        let receipt = confirmation.map(|record| -> Result<_> {
            Ok(Frame::Receipt { offer: record.offer.reference()?, confirmation: record.receipt.context("Подтверждение связи")? })
        }).transpose()?;
        let cursor = &mut self.disclosure_cursor[context_index(c)];
        let turn = *cursor;
        *cursor = cursor.wrapping_add(1);
        Ok(if turn % 2 == 0 { receipt.or(offer) } else { offer.or(receipt) })
    }

    pub(in crate::ordered_dialog::runtime2) fn ingest_disclosure(&mut self, c: u8, frame: Frame) -> Result<()> {
        let direction = match &frame { Frame::Offer(_) => Direction::Received, Frame::Receipt { .. } => Direction::Sent };
        let (context, carrier, deadline) = self.disclosure_carrier(c, direction)?;
        let wall = now()?;
        let operation = match frame {
            Frame::Offer(offer) => {
                offer.verify(carrier.each_ref(), wall)?;
                if self.repository.scoped_disclosure(context, direction)?.is_some_and(|prior| prior.offer == *offer) {
                    return Ok(());
                }
                Operation::Offer(offer)
            }
            Frame::Receipt { offer, confirmation } => {
                let value = self.repository.scoped_disclosure(context, direction)?.context("Неизвестное подтверждение связи")?;
                ensure!(value.offer.reference()? == offer, "Предложение связи изменилось");
                confirmation.verify(&value.offer, carrier.each_ref(), wall)?;
                if value.receipt.as_ref() == Some(&confirmation) { return Ok(()); }
                Operation::Confirm { offer, receipt: confirmation }
            }
        };
        self.store_disclosure(context, direction, operation, wall, deadline)
    }

    fn store_disclosure(&mut self, context: db::contacts::ContextRef, direction: Direction,
        operation: Operation, wall: u64, deadline: u64,
    ) -> Result<()> {
        let expires = match &operation {
            Operation::Offer(offer) => offer.intent().expires.min(deadline),
            Operation::Confirm { .. } => deadline,
        };
        let generation = self.repository.generation();
        let change = db::ScopedDisclosureChange { context, direction, operation, wall };
        let result = self.repository.account_commit(generation, shared_admin::random()?,
            db::AccountOperation::ScopedDisclosure(Box::new(change)), &mut || {
                if self.stop.load(std::sync::atomic::Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("OwnerStopped"));
                }
                let commit_wall = now().map_err(|_| db::Error::PolicyRejected("ClockBlocked"))?;
                if !(wall..expires).contains(&commit_wall) {
                    return Err(db::Error::PolicyRejected("Disclosure permission expired"));
                }
                Ok(())
            });
        if self.repository.requires_reopen() { self.needs_reopen = true; }
        result?;
        Ok(())
    }
}
