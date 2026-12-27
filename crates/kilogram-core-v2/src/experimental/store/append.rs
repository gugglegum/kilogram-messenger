//! A bounded profile journal. It contains only recent immutable index runs,
//! checkpoints and multi-dialog sends. Single sends keep their own journal.
//! At rotation publish the surviving keys and the next slot in ONE transaction.
use super::*;
use crate::experimental::archive::{Objects, Patch};
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

const LIMIT: u64 = 256 * 1024;
const MAX_RECORDS: u64 = 64;
const SELECT: TableDefinition<u8, &[u8]> = TableDefinition::new("kilogram2.profile.log.1");

#[derive(Serialize, Deserialize)]
pub(crate) struct Part {
    pub scope: Id,
    pub position: u16,
    pub frame: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Record {
    Index {
        scope: Id,
        tip: Vec<u8>,
        checkpoint: Vec<u8>,
        patch: Patch,
    },
    Group(Vec<Part>),
}

#[derive(Default, Clone)]
struct Changes {
    objects: Arc<Objects>,
    heads: BTreeMap<Vec<u8>, Option<Arc<Vec<u8>>>>,
}

pub(super) struct Snapshot {
    pub tx: redb::ReadTransaction,
    changes: Arc<Changes>,
}
impl Snapshot {
    pub fn index(self) -> (redb::ReadTransaction, Arc<Objects>) {
        (self.tx, self.changes.objects.clone())
    }
    pub fn lookup(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.changes.lookup(&self.tx, key)
    }
}

impl Changes {
    fn lookup(&self, tx: &redb::ReadTransaction, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if let Some(entry) = self.heads.get(key) {
            return Ok(entry.as_deref().cloned());
        }
        let table = tx.open_table(HEAD)?;
        Ok(table.get(key)?.map(|v| v.value().to_vec()))
    }

    fn tip(
        &self,
        tx: &redb::ReadTransaction,
        cipher: &XChaCha20Poly1305,
        scope: Id,
    ) -> Result<(Stats, Id, Id, joint::Joint)> {
        let data = self
            .lookup(tx, &head_key(scope, TIP))?
            .context("missing base tip")?;
        decode(&unseal(cipher, &tip_aad(scope)?, &data)?)
    }

    fn put(&mut self, key: &[u8], data: Vec<u8>) {
        self.heads.insert(key.to_vec(), Some(Arc::new(data)));
    }
    fn apply(
        &mut self,
        tx: &redb::ReadTransaction,
        cipher: &XChaCha20Poly1305,
        entry: Record,
    ) -> Result<()> {
        match entry {
            Record::Index {
                scope,
                tip,
                checkpoint,
                patch,
            } => {
                let (_, _, _, previous) = self.tip(tx, cipher, scope)?;
                for pos in previous.slots {
                    self.heads.insert(piece_key(scope, pos).to_vec(), None);
                }
                self.heads.insert(head_key(scope, SERVICED).to_vec(), None);
                self.put(&head_key(scope, TIP), tip);
                self.put(&head_key(scope, SNAPSHOT), checkpoint);
                patch.merge(Arc::make_mut(&mut self.objects))?;
            }
            Record::Group(parts) => {
                ensure!((2..=16).contains(&parts.len()), "invalid group");
                let mut seen = std::collections::BTreeSet::new();
                for Part {
                    scope,
                    position,
                    frame,
                } in parts
                {
                    ensure!(seen.insert(scope), "duplicate member");
                    let (base, chain, anchor, mut joint) = self.tip(tx, cipher, scope)?;
                    joint.push(position, &frame)?;
                    let key = piece_key(scope, position);
                    ensure!(self.lookup(tx, &key)?.is_none(), "occupied group position");
                    self.put(&key, frame);
                    // The journal contains the delta only. Rebuild the per-chat
                    // authenticated tip once for reads and a possible fold.
                    self.put(
                        &head_key(scope, TIP),
                        seal(cipher, &tip_aad(scope)?, &(base, chain, anchor, joint))?,
                    );
                }
            }
        }
        Ok(())
    }

    fn publish(&self, tx: &redb::WriteTransaction) -> Result<()> {
        crate::experimental::archive::publish(tx, &self.objects)?;
        let mut table = tx.open_table(HEAD)?;
        for (k, v) in &self.heads {
            if let Some(value) = v {
                table.insert(k.as_slice(), value.as_slice())?;
            } else {
                table.remove(k.as_slice())?;
            }
        }
        Ok(())
    }
}

pub(super) fn head_key(scope: Id, tag: u8) -> [u8; 33] {
    let mut k = [0; 33];
    k[..32].copy_from_slice(&scope);
    k[32] = tag;
    k
}

pub(super) fn piece_key(scope: Id, n: u16) -> [u8; 35] {
    let mut k = [0; 35];
    k[..33].copy_from_slice(&head_key(scope, 3));
    k[33..].copy_from_slice(&n.to_be_bytes());
    k
}

pub(super) fn tip_aad(scope: Id) -> Result<Id> {
    crate::digest(&("kilogram.segmented.tip.2", scope))
}

#[derive(Clone)]
pub(crate) struct Log(Arc<Mutex<State>>);
pub(crate) struct State {
    files: tail::Files,
    counts: Arc<store_io::Counts>,
    cipher: XChaCha20Poly1305,
    storage: XChaCha20Poly1305,
    binding: Id,
    generation: u64,
    anchor: Id,
    chain: Id,
    stats: Stats,
    changes: Arc<Changes>,
    uncertain: bool,
    #[cfg(test)]
    pub(crate) fault: Option<Crash>,
}

#[cfg(test)]
pub(crate) enum Crash {
    Extension,
    BeforeFold,
    AfterFold,
}

impl Log {
    pub(crate) fn lock(&self) -> Result<MutexGuard<'_, State>> {
        let state = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("profile journal lock"))?;
        ensure!(!state.uncertain, "profile journal needs reopen");
        Ok(state)
    }
    pub(crate) fn open(
        path: &Path,
        db: &store_io::Shared,
        counts: Arc<store_io::Counts>,
        key: &Id,
        binding: Id,
        create: bool,
    ) -> Result<Self> {
        let dir = path.with_added_extension("chats");
        if create {
            std::fs::create_dir(&dir)?;
        }
        ensure!(dir.symlink_metadata()?.is_dir(), "profile directory");
        let files = tail::Files::pair(
            &dir.join("active"),
            if create {
                Access::Create
            } else {
                Access::Resume
            },
            counts.clone(),
            [".kgp0", ".kgp1"],
        )?;
        let derived = Zeroizing::new(blake3::derive_key("kilogram.profile.log.1", key));
        let cipher = XChaCha20Poly1305::new((&*derived).into());
        let mut state = State {
            files,
            counts,
            cipher,
            storage: XChaCha20Poly1305::new(key.into()),
            binding,
            generation: 0,
            anchor: [0; 32],
            chain: [0; 32],
            stats: Stats::default(),
            changes: Arc::default(),
            uncertain: false,
            #[cfg(test)]
            fault: None,
        };
        if create {
            let tx = db.begin_write()?;
            state.select(&tx, 0)?;
            tx.commit()?;
        } else {
            let tx = db.begin_read()?;
            let selector = tx
                .open_table(SELECT)?
                .get(0)?
                .context("missing log selector")?
                .value()
                .to_vec();
            state.generation = decode(&unseal(&state.cipher, &binding, &selector)?)?;
            state.anchor = *blake3::hash(&selector).as_bytes();
            state.chain = state.anchor;
            state.replay(&tx)?;
            state.files.clear(state.generation ^ 1)?;
        }
        Ok(Self(Arc::new(Mutex::new(state))))
    }
}

impl State {
    // The random sealed selector also prevents mixing generations from two
    // different profile initializations with the same account key.
    fn select(&mut self, tx: &redb::WriteTransaction, generation: u64) -> Result<()> {
        let selector = seal(&self.cipher, &self.binding, &generation)?;
        let anchor = *blake3::hash(&selector).as_bytes();
        let data = tail::footer(&self.cipher, anchor, Stats::default(), anchor)?;
        self.files.clear(generation)?;
        self.files.write(self.files.file(generation), 0, &data)?;
        self.files.sync(generation)?;
        tx.open_table(SELECT)?.insert(0, selector.as_slice())?;
        self.anchor = anchor;
        self.chain = anchor;
        self.stats = Stats::default();
        self.generation = generation;
        Ok(())
    }

    fn next(&self, bytes: &[u8]) -> (Stats, Id) {
        (
            Stats {
                commits: self.stats.commits + 1,
                sealed_bytes: self.stats.sealed_bytes + bytes.len() as u64,
            },
            *blake3::hash(bytes).as_bytes(),
        )
    }
    fn replay(&mut self, tx: &redb::ReadTransaction) -> Result<()> {
        ensure!(
            self.files.file(self.generation).metadata()?.len() <= LIMIT + FRAME_OVERHEAD as u64,
            "profile replay bound"
        );
        let bytes = self.files.read(self.generation)?;
        self.counts
            .read
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        let mut rest = bytes.as_slice();
        loop {
            let (record, next) = tail::frame(rest)?;
            if record.len() == FRAME_OVERHEAD {
                let aad = tail::aad(self.anchor, self.stats, self.chain)?;
                ensure!(
                    unseal(&self.cipher, &aad, record)?.is_empty(),
                    "invalid profile footer"
                );
                // An interrupted extension may follow an intact commit marker.
                ensure!(
                    next.is_empty()
                        || (self.stats.commits < MAX_RECORDS
                            && self.stats.sealed_bytes + next.len() as u64 <= LIMIT),
                    "invalid profile extension"
                );
                if !next.is_empty() {
                    self.files
                        .file(self.generation)
                        .set_len((bytes.len() - next.len()) as u64)?;
                    self.counts.resize();
                }
                self.files.sync(self.generation)?;
                return Ok(());
            }
            ensure!(
                self.stats.commits < MAX_RECORDS
                    && self.stats.sealed_bytes + record.len() as u64 <= LIMIT,
                "oversize profile journal"
            );
            let change = decode(&unseal(&self.cipher, &self.chain, record)?)?;
            Arc::make_mut(&mut self.changes).apply(tx, &self.storage, change)?;
            (self.stats, self.chain) = self.next(record);
            rest = next;
        }
    }

    pub(crate) fn direct(
        &mut self,
        db: &store_io::Shared,
        group: Record,
        update: impl FnOnce(&redb::WriteTransaction) -> Result<()>,
    ) -> Result<()> {
        if self.stats.commits > 0 {
            self.uncertain = true;
            Arc::make_mut(&mut self.changes).apply(&db.begin_read()?, &self.storage, group)?;
            return self.publish(db, update);
        }
        let mut changes = Changes::default();
        changes.apply(&db.begin_read()?, &self.storage, group)?;
        let mut tx = db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        update(&tx)?;
        changes.publish(&tx)?;
        self.uncertain = true;
        tx.commit()?;
        self.uncertain = false;
        Ok(())
    }

    pub(crate) fn fold(&mut self, db: &store_io::Shared) -> Result<()> {
        if self.stats.commits == 0 {
            return Ok(());
        }
        self.uncertain = true;
        self.publish(db, |_| Ok(()))
    }

    fn publish(
        &mut self,
        db: &store_io::Shared,
        update: impl FnOnce(&redb::WriteTransaction) -> Result<()>,
    ) -> Result<()> {
        // Recheck the committed prefix before releasing the journal slots.
        let data = self.files.read(self.generation)?;
        let mut rest = data.as_slice();
        let mut chain = self.anchor;
        for _ in 0..self.stats.commits {
            let (entry, more) = tail::frame(rest)?;
            unseal(&self.cipher, &chain, entry)?;
            chain = *blake3::hash(entry).as_bytes();
            rest = more;
        }
        let aad = tail::aad(self.anchor, self.stats, chain)?;
        ensure!(
            chain == self.chain && unseal(&self.cipher, &aad, rest)?.is_empty(),
            "changed profile log"
        );
        let mut tx = db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        update(&tx)?;
        self.changes.publish(&tx)?;
        let generation = self
            .generation
            .checked_add(1)
            .context("profile generation exhausted")?;
        self.select(&tx, generation)?;
        #[cfg(test)]
        if matches!(self.fault, Some(Crash::BeforeFold)) {
            anyhow::bail!("before profile fold");
        }
        tx.commit()?;
        #[cfg(test)]
        if matches!(self.fault, Some(Crash::AfterFold)) {
            anyhow::bail!("after profile fold");
        }
        self.files.clear(generation ^ 1)?;
        self.changes = Arc::default();
        self.uncertain = false;
        Ok(())
    }

    pub(crate) fn append(&mut self, db: &store_io::Shared, change: Record) -> Result<u64> {
        let payload = Zeroizing::new(postcard::to_allocvec(&change)?);
        let size = payload.len() + FRAME_OVERHEAD;
        // A single large change goes straight to the cold store together with
        // all surviving changes. It never invalidates the bounded replay rule.
        let full =
            self.stats.commits >= MAX_RECORDS || self.stats.sealed_bytes + size as u64 > LIMIT;
        let record = if full {
            None
        } else {
            Some(seal_payload(&self.cipher, &self.chain, &payload)?)
        };
        let tx = db.begin_read()?;
        self.uncertain = true;
        Arc::make_mut(&mut self.changes).apply(&tx, &self.storage, change)?;
        drop(tx);
        let Some(record) = record else {
            self.publish(db, |_| Ok(()))?;
            return Ok(0);
        };
        let (stats, chain) = self.next(&record);
        let footer = tail::footer(&self.cipher, self.anchor, stats, chain)?;
        let offset = self.stats.sealed_bytes;
        let file = self.files.file(self.generation);
        ensure!(
            file.metadata()?.len() == offset + FRAME_OVERHEAD as u64,
            "profile length changed"
        );
        let (header, body) = record.split_at(FRAME_OVERHEAD);
        let mut extension = body.to_vec();
        extension.extend_from_slice(&footer);
        self.files
            .write(file, offset + FRAME_OVERHEAD as u64, &extension)?;
        #[cfg(test)]
        if matches!(self.fault, Some(Crash::Extension)) {
            anyhow::bail!("interrupted profile extension");
        }
        self.files.write(file, offset, header)?;
        self.files.sync(self.generation)?;
        self.stats = stats;
        self.chain = chain;
        self.uncertain = false;
        Ok((record.len() + FRAME_OVERHEAD) as u64)
    }
}

impl Store {
    pub(super) fn index_snapshot(&self) -> Result<Snapshot> {
        let log = self.log.as_ref().map(Log::lock).transpose()?;
        // Never pair a pre-rotation read transaction with a post-rotation map.
        Ok(Snapshot {
            tx: self.read_tx()?,
            changes: log.as_ref().map(|s| s.changes.clone()).unwrap_or_default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn profile_bytes(&self) -> Result<Vec<u8>> {
        let log = self.log.as_ref().context("missing journal")?.lock()?;
        log.files.read(log.generation)
    }

    #[cfg(test)]
    pub(crate) fn interrupt_profile(&self, point: Crash) -> Result<()> {
        self.log.as_ref().context("missing journal")?.lock()?.fault = Some(point);
        Ok(())
    }

    pub fn consolidate(&self) -> Result<()> {
        if let (Some(log), Medium::Table(db)) = (&self.log, &self.medium) {
            log.lock()?.fold(db)?;
        }
        Ok(())
    }
}
