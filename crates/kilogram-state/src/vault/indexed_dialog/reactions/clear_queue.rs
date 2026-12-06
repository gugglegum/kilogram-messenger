use super::*;

// Prepay the request, latest-result growth and queue records in the shared Vault.
const CANONICAL_RESERVE: u64 = 2048;

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
struct Queue {
    first: Option<Id>,
    last: Option<Id>,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
struct Link {
    previous: Option<Id>,
    next: Option<Id>,
}

fn fund_count() -> Result<Key> {
    state_key(b"kg:vault:reaction-clear-fund-count/v1", &[])
}

fn fund(slot: OwnSlot) -> Result<Key> {
    state_key(b"kg:vault:reaction-clear-fund/v1", &slot.id()?)
}

fn queue(domain: Domain) -> Result<Key> {
    match domain {
        Domain::Direct { context, .. } => state_key(b"kg:vault:reaction-clear-direct/v1", &context),
        Domain::Group { room, .. } | Domain::Channel { room, .. } => room_queue(room),
    }
}

fn room_queue(room: Id) -> Result<Key> {
    state_key(b"kg:vault:reaction-clear-room/v1", &room)
}

fn link(id: Id) -> Result<Key> {
    state_key(b"kg:vault:reaction-clear-link/v1", &id)
}

impl<
    'a,
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
> Work<'a, N, V>
{
    pub(super) fn clear_fund_canonical(&mut self) -> Result<u64> {
        Ok(u64::from(self.reaction_read::<u32>(fund_count()?)?.unwrap_or(0)) * CANONICAL_RESERVE)
    }

    pub(super) fn has_funded_clear(&mut self, slot: OwnSlot) -> Result<bool> {
        match self.reaction_read::<Id>(fund(slot)?)? {
            Some(id) if id == slot.id()? => Ok(true),
            None => Ok(false),
            _ => Err(Error::Integrity("reaction clear fund binding")),
        }
    }

    pub(super) fn reserve_clear(&mut self, slot: OwnSlot) -> Result<()> {
        let key = fund(slot)?;
        if self.has_funded_clear(slot)? {
            return Ok(());
        }
        let count = self.reaction_read::<u32>(fund_count()?)?.unwrap_or(0);
        if count >= ACTIVE_LIMIT {
            return Err(Error::Quota);
        }
        self.reaction_write(fund_count()?, &(count + 1))?;
        let token = packed(&slot.id()?)?;
        self.update_reaction_metadata(None, Some(&token))?;
        let reserve = CANONICAL_RESERVE + 5 * self.value_charge(0);
        self.put(key, &token, reserve, true)
    }

    pub(super) fn spend_clear_fund(&mut self, slot: OwnSlot) -> Result<()> {
        let count = self.reaction_read::<u32>(fund_count()?)?.unwrap_or(0);
        let next = count
            .checked_sub(1)
            .ok_or(Error::Integrity("reaction clear fund"))?;
        self.reaction_write(fund_count()?, &next)?;
        self.reaction_remove(fund(slot)?)
    }

    pub(super) fn enqueue_funded_clear(&mut self, slot: OwnSlot) -> Result<()> {
        let id = slot.id()?;
        if self.reaction_read::<Link>(link(id)?)?.is_some() {
            return Ok(());
        }
        let key = queue(slot.domain)?;
        let mut endpoints: Queue = self.reaction_read(key)?.unwrap_or_default();
        let previous = endpoints.last;
        if let Some(last) = previous {
            let mut last_link = self.clear_link(last)?;
            if last_link.next.is_some() {
                return Err(Error::Integrity("reaction clear tail"));
            }
            last_link.next = Some(id);
            self.reaction_write(link(last)?, &last_link)?;
        } else {
            endpoints.first = Some(id);
        }
        endpoints.last = Some(id);
        self.reaction_write(
            link(id)?,
            &Link {
                previous,
                next: None,
            },
        )?;
        self.reaction_write(key, &endpoints)
    }

    pub(super) fn has_queued_clear(&mut self, slot: OwnSlot) -> Result<bool> {
        Ok(self.reaction_read::<Link>(link(slot.id()?)?)?.is_some())
    }

    pub(super) fn remove_funded_clear(&mut self, slot: OwnSlot) -> Result<()> {
        let id = slot.id()?;
        let Some(linkage) = self.reaction_read::<Link>(link(id)?)? else {
            return Ok(());
        };
        let key = queue(slot.domain)?;
        let mut endpoints: Queue = self
            .reaction_read(key)?
            .ok_or(Error::Integrity("reaction clear queue"))?;
        if let Some(previous) = linkage.previous {
            let mut previous_link = self.clear_link(previous)?;
            if previous_link.next != Some(id) {
                return Err(Error::Integrity("reaction clear predecessor"));
            }
            previous_link.next = linkage.next;
            self.reaction_write(link(previous)?, &previous_link)?;
        } else if endpoints.first == Some(id) {
            endpoints.first = linkage.next;
        } else {
            return Err(Error::Integrity("reaction clear head"));
        }
        if let Some(next) = linkage.next {
            let mut next_link = self.clear_link(next)?;
            if next_link.previous != Some(id) {
                return Err(Error::Integrity("reaction clear successor"));
            }
            next_link.previous = linkage.previous;
            self.reaction_write(link(next)?, &next_link)?;
        } else if endpoints.last == Some(id) {
            endpoints.last = linkage.previous;
        } else {
            return Err(Error::Integrity("reaction clear tail"));
        }
        self.reaction_remove(link(id)?)?;
        if endpoints.first.is_none() != endpoints.last.is_none() {
            return Err(Error::Integrity("reaction clear endpoints"));
        }
        if endpoints.first.is_none() {
            self.reaction_remove(key)
        } else {
            self.reaction_write(key, &endpoints)
        }
    }

    pub(super) fn funded_clear_front(&mut self, domain: Domain) -> Result<Option<RequestOutcome>> {
        self.clear_front(queue(domain)?)
    }

    pub(super) fn funded_clear_front_for_room(
        &mut self,
        room: Id,
    ) -> Result<Option<RequestOutcome>> {
        self.clear_front(room_queue(room)?)
    }

    fn clear_front(&mut self, key: Key) -> Result<Option<RequestOutcome>> {
        let Some(endpoints) = self.reaction_read::<Queue>(key)? else {
            return Ok(None);
        };
        let id = endpoints
            .first
            .ok_or(Error::Integrity("reaction clear head"))?;
        let outcome: RequestOutcome = self
            .reaction_read(desired_key_for_id(id)?)?
            .ok_or(Error::Integrity("reaction clear desired"))?;
        if outcome.command.slot.id()? != id
            || queue(outcome.command.slot.domain)? != key
            || outcome.command.intent.choice.is_some()
            || outcome.state != RequestState::Desired
        {
            return Err(Error::Integrity("reaction clear binding"));
        }
        Ok(Some(outcome))
    }

    fn clear_link(&mut self, id: Id) -> Result<Link> {
        self.reaction_read(link(id)?)?
            .ok_or(Error::Integrity("reaction clear link"))
    }
}
