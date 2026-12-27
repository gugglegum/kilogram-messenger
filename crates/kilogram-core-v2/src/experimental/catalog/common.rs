use super::*;
use crate::{
    experimental::Backend,
    storage::{Binding, CardReader, CommitResult, ProfileStore, Update},
};
use vodozemac::olm::Session;

impl Card {
    pub(super) fn set(&mut self, prefix: Prefix) {
        self.incoming = prefix.received;
        self.outgoing = prefix.sent;
        self.outstanding = prefix.outstanding;
        self.needs_refresh = false;
    }
}

impl Catalog {
    fn check(&self, binding: &Binding<'_>) -> Result<()> {
        ensure!(binding.local == self.0.local, "wrong profile device");
        let index_key =
            Zeroizing::new(blake3::derive_key("kilogram2.catalog.index.1", binding.key));
        ensure!(*self.0.lookup_key == *index_key, "wrong profile key");
        Ok(())
    }

    pub fn timeline(
        &self,
        profile: crate::Profile,
        scope: Id,
    ) -> Result<crate::experimental::Timeline> {
        self.check(&profile.binding(scope))?;
        Ok(crate::experimental::Timeline(Owner::restore(
            &self.0.path,
            crate::experimental::Engine::Segmented,
            profile,
            scope,
            crate::experimental::store::Access::Browse,
            Some(self.database()),
        )?))
    }

    pub fn attach(&self, owner: &mut Owner) -> Result<()> {
        owner.ready()?;
        ensure!(
            owner.profile.signer.device_id() == self.0.local,
            "wrong catalog owner"
        );
        self.register(&mut owner.storage, owner.scope, owner.profile.peer)
    }

    fn register(&self, owner: &mut Backend, scope: Id, peer: DeviceId) -> Result<()> {
        ensure!(owner.registration.is_none(), "already attached");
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
                peer,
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

impl CardReader for Cards {
    fn page(&mut self, limit: usize) -> Result<Vec<Card>> {
        Cards::page(self, limit)
    }
}

impl ProfileStore for Catalog {
    type Dialog = Backend;
    type Cards = Cards;

    fn create(path: &Path, local: DeviceId, key: &Id) -> Result<Self> {
        Catalog::create(path, local, key)
    }
    fn open(path: &Path, local: DeviceId, key: &Id) -> Result<Self> {
        Catalog::open(path, local, key)
    }
    fn snapshot(&self) -> Result<Cards> {
        Catalog::snapshot(self)
    }

    fn insert(&self, binding: Binding<'_>, session: &Session) -> Result<Backend> {
        self.check(&binding)?;
        ensure!(
            crate::Profile::generation(binding.local, binding.peer, session)? == binding.scope,
            "wrong generation"
        );
        let mut storage = Backend::open(
            &self.0.path,
            crate::experimental::Engine::Segmented,
            &binding,
            crate::experimental::store::Access::Create,
            Some(self.database()),
        )?;
        storage.start(session)?;
        self.register(&mut storage, binding.scope, binding.peer)?;
        Ok(storage)
    }

    fn load(&self, binding: Binding<'_>) -> Result<(Backend, Session)> {
        self.check(&binding)?;
        let mut storage = Backend::open(
            &self.0.path,
            crate::experimental::Engine::Segmented,
            &binding,
            crate::experimental::store::Access::Resume,
            Some(self.database()),
        )?;
        let session = storage.store.restore_session()?;
        ensure!(
            crate::Profile::generation(binding.local, binding.peer, &session)? == binding.scope,
            "wrong generation"
        );
        self.register(&mut storage, binding.scope, binding.peer)?;
        Ok((storage, session))
    }

    fn owns(&self, owner: &Backend) -> bool {
        owner.registration.as_ref().is_some_and(|reg| {
            !reg.uncertain
                && Arc::ptr_eq(&self.0, &reg.catalog)
                && Arc::ptr_eq(&self.0.counts, &owner.store.counts)
        })
    }

    fn commit_group(&self, updates: &mut [Update<'_, Backend>]) -> CommitResult {
        self.atomic(updates)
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
    pub(crate) uncertain: bool,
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

    pub(crate) fn publish(&mut self, prefix: Prefix, read: Option<u64>) -> Result<()> {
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
