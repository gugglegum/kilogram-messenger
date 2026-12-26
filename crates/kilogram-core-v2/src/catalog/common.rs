use super::*;
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Card {
    pub scope: Id,
    pub peer: DeviceId,
    pub incoming: Frontier,
    pub outgoing: Frontier,
    pub outstanding: usize,
    pub read_through: u64,
    pub needs_refresh: bool,
}

impl Card {
    /// A stale counter must not be presented as an exact number.
    pub fn unread(&self) -> Option<u64> {
        if self.needs_refresh {
            return None;
        }
        self.incoming.number.checked_sub(self.read_through)
    }

    pub(super) fn set(&mut self, prefix: Prefix) {
        self.incoming = prefix.received;
        self.outgoing = prefix.sent;
        self.outstanding = prefix.outstanding;
        self.needs_refresh = false;
    }
}

impl Catalog {
    fn check(&self, profile: &crate::Profile) -> Result<()> {
        ensure!(
            profile.signer.device_id() == self.0.local,
            "wrong profile device"
        );
        let index_key = Zeroizing::new(blake3::derive_key(
            "kilogram2.catalog.index.1",
            &*profile.storage_key,
        ));
        ensure!(*self.0.lookup_key == *index_key, "wrong profile key");
        Ok(())
    }

    /// Each dialog is addressed by a distinct opaque slot.
    pub fn create_dialog(
        &self,
        profile: crate::Profile,
        session: vodozemac::olm::Session,
    ) -> Result<Owner> {
        self.check(&profile)?;
        let mut owner = Owner::create_in(
            &self.0.path,
            crate::Engine::Segmented,
            profile,
            session,
            Some(self.database()),
        )?;
        self.attach(&mut owner)?;
        Ok(owner)
    }

    pub fn open_dialog(&self, profile: crate::Profile, scope: Id) -> Result<Owner> {
        self.check(&profile)?;
        let mut owner = Owner::restore(
            &self.0.path,
            crate::Engine::Segmented,
            profile,
            scope,
            crate::store::Access::Resume,
            Some(self.database()),
        )?;
        self.attach(&mut owner)?;
        Ok(owner)
    }

    pub fn timeline(&self, profile: crate::Profile, scope: Id) -> Result<crate::Timeline> {
        self.check(&profile)?;
        Ok(crate::Timeline(Owner::restore(
            &self.0.path,
            crate::Engine::Segmented,
            profile,
            scope,
            crate::store::Access::Browse,
            Some(self.database()),
        )?))
    }

    pub fn attach(&self, owner: &mut Owner) -> Result<()> {
        owner.ready()?;
        ensure!(
            owner.registration.is_none() && owner.profile.signer.device_id() == self.0.local,
            "wrong catalog owner"
        );
        let scope = owner.scope;
        ensure!(
            self.0
                .active
                .lock()
                .map_err(|_| anyhow::anyhow!("catalog lock"))?
                .insert(scope),
            "scope already open"
        );
        let mut reg = Registration {
            catalog: self.0.clone(),
            uncertain: false,
            card: Card {
                scope,
                peer: owner.profile.peer,
                incoming: Frontier::default(),
                outgoing: Frontier::default(),
                outstanding: 0,
                read_through: 0,
                needs_refresh: false,
            },
        };
        reg.card.set(owner.history.prefix());
        reg.card = self.0.save(reg.card, true)?;
        owner.registration = Some(reg);
        Ok(())
    }
}

impl Keys {
    pub(super) fn new(local: DeviceId, key: &Id) -> Result<Self> {
        let derived = Zeroizing::new(blake3::derive_key("kilogram2.catalog.card.1", key));
        Ok(Self {
            cipher: XChaCha20Poly1305::new((&*derived).into()),
            binding: digest(&("kilogram2.catalog.1", local))?,
        })
    }
    pub(super) fn decode_card(&self, rank: u64, bytes: &[u8]) -> Result<Card> {
        let card: Card = decode(&unseal(
            &self.cipher,
            &digest(&(self.binding, rank))?,
            bytes,
        )?)?;
        ensure!(
            card.read_through <= card.incoming.number,
            "invalid read marker"
        );
        Ok(card)
    }
}

pub(crate) struct Registration {
    pub(super) catalog: Arc<Inner>,
    pub(super) card: Card,
    pub(super) uncertain: bool,
}

impl Registration {
    pub(crate) fn counts(&self) -> Arc<store_io::Counts> {
        self.catalog.counts.clone()
    }
    fn save(&mut self, next: Card) -> Result<()> {
        self.uncertain = true;
        self.card = self.catalog.save(next, false)?;
        self.uncertain = false;
        Ok(())
    }

    pub fn invalidate(&mut self) -> Result<()> {
        ensure!(!self.uncertain, "catalog reopen required");
        if !self.card.needs_refresh {
            let mut next = self.card;
            next.needs_refresh = true;
            self.save(next)?;
        }
        Ok(())
    }

    fn publish(&mut self, prefix: Prefix, read: Option<u64>) -> Result<()> {
        ensure!(!self.uncertain, "catalog reopen required");
        let mut next = self.card;
        next.set(prefix);
        if let Some(n) = read {
            next.read_through = n;
        }
        if next != self.card {
            self.save(next)?;
        }
        Ok(())
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Ok(mut active) = self.catalog.active.lock() {
            active.remove(&self.card.scope);
        }
    }
}

impl Owner {
    /// Refresh at an explicit UI or batching boundary, not on every packet.
    pub fn publish_card(&mut self) -> Result<()> {
        self.ready()?;
        if let Some(reg) = &mut self.registration {
            reg.publish(self.history.prefix(), None)?;
        }
        Ok(())
    }

    /// Requires the exact current saved frontier. Never includes RAM previews.
    pub fn mark_read(&mut self, through: Frontier) -> Result<()> {
        ensure!(through == self.frontier()?, "stale read boundary");
        self.registration
            .as_mut()
            .context("missing catalog")?
            .publish(self.history.prefix(), Some(through.number))
    }

    pub fn shutdown(&mut self) -> Result<()> {
        self.flush()?;
        self.finish_checkpoint()?;
        self.publish_card()
    }

    pub(crate) fn invalidate_card(&mut self) -> Result<()> {
        if let Some(reg) = &mut self.registration {
            reg.invalidate()?;
        }
        Ok(())
    }
}
