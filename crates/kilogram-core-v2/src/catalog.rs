//! An account's paged projection. The catalog never walks conversation files.
//! Only a bound Owner may update a card. Dirty cards are hints after a crash,
//! never a delivery cursor, source of proofs, or permission to mark a row read.
mod joint;
use crate::{
    DeviceId, Frontier, Id, Owner, Prefix, decode, digest,
    store::{seal, unseal},
    store_io,
};
use anyhow::{Context, Result, ensure};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
pub use joint::Ready;
use redb::{
    Database, Durability, ReadTransaction, ReadableDatabase, ReadableTable, ReadableTableMetadata,
    TableDefinition,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex, atomic::Ordering},
};
use zeroize::Zeroizing;

const HEAD: TableDefinition<u8, &[u8]> = TableDefinition::new("kg2.catalog.head");
const ROWS: TableDefinition<u64, &[u8]> = TableDefinition::new("kg2.catalog.cards");
const INDEX: TableDefinition<&[u8], u64> = TableDefinition::new("kg2.catalog.scopes");
const MAX_CARDS: usize = 64;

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

    fn set(&mut self, prefix: Prefix) {
        self.incoming = prefix.received;
        self.outgoing = prefix.sent;
        self.outstanding = prefix.outstanding;
        self.needs_refresh = false;
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Header {
    latest: u64,
    count: u64,
}

#[derive(Clone)]
struct Keys {
    cipher: XChaCha20Poly1305,
    binding: Id,
}

struct Inner {
    db: store_io::Shared,
    log: crate::store::append::Log,
    path: std::path::PathBuf,
    local: DeviceId,
    keys: Keys,
    lookup_key: Zeroizing<Id>,
    active: Mutex<BTreeSet<Id>>,
    counts: Arc<store_io::Counts>,
}

pub struct Catalog(Arc<Inner>);

/// A consistent newest-first view. Drop when the user leaves this list to
/// let redb release old pages, then acquire a fresh view for new activity.
pub struct Cards {
    source: Keys,
    tx: ReadTransaction,
    reader: Option<redb::ReadOnlyDatabase>,
    _lease: Option<store_io::Shared>,
    before: Option<u64>,
    remaining: u64,
    decoded: u64,
}

impl Cards {
    /// redb cache counters for a cold, read-only view when metrics are enabled.
    pub fn cache(&self) -> Option<(u64, usize)> {
        self.reader.as_ref().and_then(|db| {
            let stats = db.cache_stats();
            (stats.read_misses() > 0).then_some((stats.read_misses(), stats.used_bytes()))
        })
    }
    pub fn remaining(&self) -> u64 {
        self.remaining
    }
    pub fn decoded(&self) -> u64 {
        self.decoded
    }

    pub fn page(&mut self, limit: usize) -> Result<Vec<Card>> {
        ensure!(
            (1..=MAX_CARDS).contains(&limit),
            "invalid catalog page size"
        );
        let table = self.tx.open_table(ROWS)?;
        let range = match self.before {
            Some(end) => table.range(..end)?,
            None => table.iter()?,
        };
        let mut rows = Vec::with_capacity(limit);
        let mut cursor = self.before;
        for row in range.rev().take(limit) {
            let (key, data) = row?;
            let rank = key.value();
            rows.push(self.source.decode_card(rank, data.value())?);
            cursor = Some(rank);
        }
        ensure!(
            rows.len() as u64 == self.remaining.min(limit as u64),
            "missing catalog rows"
        );
        // On any error the cursor remains at the first unread card.
        self.remaining -= rows.len() as u64;
        self.decoded += rows.len() as u64;
        self.before = cursor;
        Ok(rows)
    }
}

impl Catalog {
    /// Application startup may require a writer after a crash. Only redb's
    /// explicit repair-required signal permits this fallback. Keep that
    /// writer for the recovered profile instead of opening the file twice.
    pub fn first_page(
        path: &Path,
        local: DeviceId,
        key: &Id,
        limit: usize,
    ) -> Result<(Vec<Card>, Option<Self>)> {
        ensure!(
            (1..=MAX_CARDS).contains(&limit),
            "invalid catalog page size"
        );
        match Self::browse(path, local, key) {
            Ok(mut view) => Ok((view.page(limit)?, None)),
            Err(error)
                if matches!(
                    error.downcast_ref::<redb::DatabaseError>(),
                    Some(redb::DatabaseError::RepairAborted)
                ) =>
            {
                let writer = Self::open(path, local, key)?;
                let page = writer.snapshot()?.page(limit)?;
                Ok((page, Some(writer)))
            }
            Err(error) => Err(error),
        }
    }

    /// Open only the first-screen reader before opening any writers. Drop
    /// the view before acquiring the account's writable catalog.
    pub fn browse(path: &Path, local: DeviceId, key: &Id) -> Result<Cards> {
        let source = Keys::new(local, key)?;
        let db = Database::builder()
            .set_cache_size(4 * 1024 * 1024)
            .open_read_only(path)?;
        let tx = db.begin_read()?;
        let remaining = source.header(&tx)?.count;
        Ok(Cards {
            source,
            tx,
            _lease: None,
            reader: Some(db),
            remaining,
            before: None,
            decoded: 0,
        })
    }
    pub fn create(path: &Path, local: DeviceId, key: &Id) -> Result<Self> {
        Self::access(path, local, key, true)
    }
    pub fn open(path: &Path, local: DeviceId, key: &Id) -> Result<Self> {
        Self::access(path, local, key, false)
    }

    fn access(path: &Path, local: DeviceId, key: &Id, create: bool) -> Result<Self> {
        let counts = Arc::new(store_io::Counts::default());
        let db = store_io::open(path, create, counts.clone())?;
        let db = store_io::Shared::new(db);
        let keys = Keys::new(local, key)?;
        let log =
            crate::store::append::Log::open(path, &db, counts.clone(), key, keys.binding, create)?;
        let inner = Inner {
            db,
            log,
            path: std::path::absolute(path)?,
            local,
            counts,
            lookup_key: Zeroizing::new(blake3::derive_key("kilogram2.catalog.index.1", key)),
            keys,
            active: Mutex::new(BTreeSet::new()),
        };
        if create {
            let mut tx = inner.db.begin_write()?;
            tx.set_durability(Durability::Immediate)?;
            // Persist allocator state to shorten writable recovery.
            tx.set_quick_repair(true);
            let bytes = seal(&inner.keys.cipher, &inner.keys.binding, &Header::default())?;
            tx.open_table(HEAD)?.insert(0, bytes.as_slice())?;
            tx.open_table(ROWS)?;
            tx.open_table(INDEX)?;
            tx.commit()?;
        } else {
            inner.keys.header(&inner.db.begin_read()?)?;
        }
        Ok(Self(Arc::new(inner)))
    }

    pub fn read_bytes(&self) -> u64 {
        self.0.counts.read.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> Result<Cards> {
        let lease = self.0.db.clone();
        let tx = lease.begin_read()?;
        let remaining = self.0.keys.header(&tx)?.count;
        Ok(Cards {
            source: self.0.keys.clone(),
            _lease: Some(lease),
            reader: None,
            tx,
            before: None,
            remaining,
            decoded: 0,
        })
    }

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

    /// All dialogs use the profile database. A keyed name chooses only
    /// the two small journal files and the immutable block directory.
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

    fn database(&self) -> crate::store::ProfileDb {
        crate::store::ProfileDb {
            db: self.0.db.clone(),
            log: self.0.log.clone(),
            counts: self.0.counts.clone(),
        }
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
    fn new(local: DeviceId, key: &Id) -> Result<Self> {
        let derived = Zeroizing::new(blake3::derive_key("kilogram2.catalog.card.1", key));
        Ok(Self {
            cipher: XChaCha20Poly1305::new((&*derived).into()),
            binding: digest(&("kilogram2.catalog.1", local))?,
        })
    }
    fn header(&self, tx: &ReadTransaction) -> Result<Header> {
        let table = tx.open_table(HEAD)?;
        let item = table.get(0)?.context("missing catalog header")?;
        let header: Header = decode(&unseal(&self.cipher, &self.binding, item.value())?)?;
        ensure!(
            header.count == tx.open_table(ROWS)?.len()?
                && header.count == tx.open_table(INDEX)?.len()?,
            "incomplete catalog"
        );
        Ok(header)
    }

    fn decode_card(&self, rank: u64, bytes: &[u8]) -> Result<Card> {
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

impl Inner {
    fn save(&self, card: Card, attaching: bool) -> Result<Card> {
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        // Persist allocator state to shorten writable recovery.
        tx.set_quick_repair(true);
        let card = self.update(&tx, card, attaching)?;
        tx.commit()?;
        Ok(card)
    }

    fn update(&self, tx: &redb::WriteTransaction, mut card: Card, attaching: bool) -> Result<Card> {
        let key = blake3::keyed_hash(&self.lookup_key, &card.scope);
        {
            let mut rows = tx.open_table(ROWS)?;
            let mut index = tx.open_table(INDEX)?;
            let mut heads = tx.open_table(HEAD)?;
            let mut head: Header = decode(&unseal(
                &self.keys.cipher,
                &self.keys.binding,
                heads.get(0)?.context("missing header")?.value(),
            )?)?;
            ensure!(
                head.count == rows.len()? && head.count == index.len()?,
                "incomplete catalog"
            );
            let previous = index.get(key.as_bytes().as_slice())?.map(|v| v.value());
            let mut bump = true;
            if let Some(rank) = previous {
                let previous_card = self
                    .keys
                    .decode_card(rank, rows.get(rank)?.context("missing card")?.value())?;
                ensure!(
                    previous_card.scope == card.scope && previous_card.peer == card.peer,
                    "wrong catalog binding"
                );
                if attaching {
                    card.read_through = previous_card.read_through;
                }
                for (old, new) in [
                    (previous_card.incoming, card.incoming),
                    (previous_card.outgoing, card.outgoing),
                ] {
                    ensure!(
                        old.number < new.number || old == new,
                        "conversation behind catalog"
                    );
                }
                ensure!(
                    previous_card.read_through <= card.read_through
                        && card.read_through <= card.incoming.number,
                    "invalid read boundary"
                );
                if previous_card == card {
                    return Ok(card);
                }
                bump = previous_card.incoming != card.incoming
                    || previous_card.outgoing != card.outgoing;
                rows.remove(rank)?;
            } else {
                ensure!(attaching, "lost catalog binding");
                head.count = head.count.checked_add(1).context("catalog capacity")?;
            }
            let rank = if bump {
                head.latest = head
                    .latest
                    .checked_add(1)
                    .context("catalog order exhausted")?;
                let data = seal(&self.keys.cipher, &self.keys.binding, &head)?;
                heads.insert(0, data.as_slice())?;
                index.insert(key.as_bytes().as_slice(), head.latest)?;
                head.latest
            } else {
                previous.context("missing previous rank")?
            };
            let data = seal(
                &self.keys.cipher,
                &digest(&(self.keys.binding, rank))?,
                &card,
            )?;
            ensure!(
                rows.insert(rank, data.as_slice())?.is_none(),
                "rank collision"
            );
        }
        Ok(card)
    }
}

pub(crate) struct Registration {
    catalog: Arc<Inner>,
    card: Card,
    uncertain: bool,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DeviceIdentity;

    // Fill an isolated catalog in a single transaction. No conversation
    // directories exist, and opening a conversation would fail this fixture.
    fn populate(db: &Inner, peer: DeviceId, count: u64) -> Result<()> {
        let tx = db.db.begin_write()?;
        {
            let mut rows = tx.open_table(ROWS)?;
            let mut index = tx.open_table(INDEX)?;
            for rank in 1..=count {
                let scope = digest(&rank)?;
                let card = Card {
                    scope,
                    peer,
                    incoming: Frontier::default(),
                    outgoing: Frontier::default(),
                    outstanding: 0,
                    read_through: 0,
                    needs_refresh: false,
                };
                let data = seal(&db.keys.cipher, &digest(&(db.keys.binding, rank))?, &card)?;
                let key = blake3::keyed_hash(&db.lookup_key, &scope);
                rows.insert(rank, data.as_slice())?;
                index.insert(key.as_bytes().as_slice(), rank)?;
            }
            let header = seal(
                &db.keys.cipher,
                &db.keys.binding,
                &Header {
                    latest: count,
                    count,
                },
            )?;
            tx.open_table(HEAD)?.insert(0, header.as_slice())?;
        }
        tx.commit()?;
        Ok(())
    }

    #[test]
    fn catalog_first_screen_and_stable_reverse_cursor() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let local = DeviceIdentity::generate()?.device_id();
        let peer = DeviceIdentity::generate()?.device_id();
        let key = [42; 32];
        let count = if std::env::var_os("KILOGRAM_V2_DEEP_ARCHIVE").is_some() {
            4096
        } else {
            100
        };
        for n in [32u64, count] {
            let path = dir.path().join(n.to_string());
            let db = Catalog::create(&path, local, &key)?;
            populate(&db.0, peer, n)?;
            drop(db);
            assert!(Catalog::open(&path, peer, &key).is_err());
            let mut reader = Catalog::browse(&path, local, &key)?;
            let front = reader.page(20)?;
            assert_eq!(reader.decoded(), 20);
            let (misses, cached) = reader.cache().context("missing read-only cache")?;
            println!("BROWSE count={n} first=20 misses={misses} cached={cached}");
            assert!(misses < 32 && cached <= 128 * 1024);
            drop(reader);
            let db = Catalog::open(&path, local, &key)?;
            let mut view = db.snapshot()?;
            assert_eq!(view.decoded(), 0);
            let start = db.read_bytes();
            assert!(view.page(0).is_err() && view.page(MAX_CARDS + 1).is_err());
            let mut first = view.page(20)?;
            assert_eq!(first, front);
            assert_eq!(view.decoded(), 20);
            assert_eq!(view.remaining(), n - 20);
            println!(
                "CATALOG count={n} first=20 opened={start} extra={} size={}",
                db.read_bytes() - start,
                std::fs::metadata(&path)?.len()
            );
            let mut changed = first[0];
            changed.scope = digest(&1u64)?;
            changed.outgoing = Frontier {
                number: 1,
                event: Some([7; 32]),
            };
            db.0.save(changed, false)?;
            let mut recent = db.snapshot()?;
            assert_eq!(recent.page(1)?, vec![changed]);
            while view.remaining() > 0 {
                first.extend(view.page(64)?);
            }
            assert!(view.page(1)?.is_empty());
            assert_eq!(first.len() as u64, n);
            for (row, rank) in first.into_iter().zip((1..=n).rev()) {
                assert_eq!(row.scope, digest(&rank)?);
                assert_eq!(row.outgoing.number, 0);
            }
        }
        Ok(())
    }
}
