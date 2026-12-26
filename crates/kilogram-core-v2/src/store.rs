//! Segmented uses a bounded redb log plus a lazy immutable archive.
//! Journal and Redb retain the original replay-all layout as controls.
use crate::{
    Batch, History, Id, Prefix,
    archive::{Archive, Collection, Prepared, Root, View},
    decode, store_io,
};
use anyhow::{Context, Result, ensure};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::Path,
    sync::{Arc, atomic::Ordering},
};
use zeroize::Zeroizing;

const LEGACY_LIMIT: u64 = 16 * 1024 * 1024;
const MAX_FRAME: usize = 512 * 1024;
const CUT_BYTES: u64 = 1024 * 1024;
const CUT_COMMITS: u64 = 256;
const TABLE: TableDefinition<u64, &[u8]> = TableDefinition::new("kilogram2.batches.1");
const HEAD: TableDefinition<u8, &[u8]> = TableDefinition::new("kilogram2.head.1");
const TIP: u8 = 0;
const SNAPSHOT: u8 = 1;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum Engine {
    Journal,
    Redb,
    Segmented,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Create,
    Resume,
    Browse,
}

enum Medium {
    Preview(redb::ReadOnlyDatabase),
    File(File),
    Table(Database),
}

#[derive(Default, Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub commits: u64,
    pub sealed_bytes: u64,
}

#[derive(Default, Debug, Serialize, Clone, Copy)]
pub struct Opening {
    pub checkpoint_bytes: u64,
    pub replay: Stats,
    pub hot_read_bytes: u64,
    pub archive_read_bytes: u64,
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    generation: u64,
    prefix: Prefix,
    root: Root,
    chain: Id,
    stats: Stats,
    session: Vec<u8>,
}

struct Packing {
    worker: std::thread::JoinHandle<Result<Prepared>>,
    prefix: Prefix,
    stats: Stats,
    chain: Id,
    session: Zeroizing<Vec<u8>>,
    late: std::collections::HashMap<u64, crate::Receipt>,
}

pub(crate) struct Store {
    counts: Arc<store_io::Counts>,
    anchor: Id,
    packing: Option<Packing>,
    pub collection: Collection,
    #[cfg(test)]
    pub(crate) hold: Option<std::sync::mpsc::Receiver<()>>,
    medium: Medium,
    chain: Id,
    snapshot_aad: Id,
    tip_aad: Id,
    cipher: XChaCha20Poly1305,
    stats: Stats,
    base: Stats,
    generation: u64,
    pub(crate) archive: Option<Archive>,
    pub(crate) opening: Opening,
    pub(crate) session: Zeroizing<Vec<u8>>,
    pub(crate) uncertain: bool,
    #[cfg(test)]
    pub(crate) fault: Option<Fault>,
}

#[cfg(test)]
pub(crate) enum Fault {
    BeforeWrite,
    BeforeSync,
    AfterSync,
    BeforeInstall,
    AfterInstall,
}

pub(crate) fn seal<T: Serialize>(
    cipher: &XChaCha20Poly1305,
    aad: &Id,
    value: &T,
) -> Result<Vec<u8>> {
    let payload = Zeroizing::new(postcard::to_allocvec(value)?);
    let len = payload.len() + 44;
    ensure!(len <= MAX_FRAME, "record too large");
    let mut frame = Vec::with_capacity(len);
    frame.extend_from_slice(&(len as u32).to_le_bytes());
    let mut nonce = [0; 24];
    getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("nonce generation"))?;
    frame.extend_from_slice(&nonce);
    frame.extend(
        cipher
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: &payload, aad })
            .map_err(|_| anyhow::anyhow!("encryption failed"))?,
    );
    Ok(frame)
}

pub(crate) fn unseal(
    cipher: &XChaCha20Poly1305,
    aad: &Id,
    data: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(
        (44..=MAX_FRAME).contains(&data.len()) && data[..4] == (data.len() as u32).to_le_bytes(),
        "frame size"
    );
    Ok(Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(&data[4..28]),
                Payload {
                    msg: &data[28..],
                    aad,
                },
            )
            .map_err(|_| anyhow::anyhow!("authentication failed"))?,
    ))
}

impl Store {
    pub fn open(
        path: &Path,
        engine: Engine,
        key: &Id,
        binding: Id,
        access: Access,
        history: &mut History,
    ) -> Result<Self> {
        let counts = Arc::new(store_io::Counts::default());
        let segmented = engine == Engine::Segmented;
        let create = access == Access::Create;
        ensure!(
            segmented || access != Access::Browse,
            "preview requires segmented profile"
        );
        // Even a not-yet-checkpointed journal must not be writable by the
        // replay-all engine. Its writer would omit the authenticated tip.
        let binding = if segmented {
            crate::digest(&("kilogram.segmented.hot.2", binding))?
        } else {
            binding
        };
        let medium = match engine {
            Engine::Journal => {
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(create)
                    .open(path)?;
                file.try_lock().context("profile already open")?;
                ensure!(
                    file.metadata()?.len() <= LEGACY_LIMIT,
                    "tail requires checkpoint"
                );
                Medium::File(file)
            }
            Engine::Segmented if access == Access::Browse => Medium::Preview(
                Database::builder()
                    .set_cache_size(4 * 1024 * 1024)
                    .open_read_only(path)?,
            ),
            Engine::Segmented => Medium::Table(store_io::open(path, create, counts.clone())?),
            Engine::Redb if create => {
                Medium::Table(Database::builder().create_file(File::create_new(path)?)?)
            }
            Engine::Redb => Medium::Table(Database::open(path)?),
        };
        let mut state = Self {
            medium,
            packing: None,
            collection: Collection::default(),
            #[cfg(test)]
            hold: None,
            counts,
            anchor: binding,
            chain: binding,
            snapshot_aad: crate::digest(&("kilogram.segmented.snapshot.1", binding))?,
            tip_aad: crate::digest(&("kilogram.segmented.tip.1", binding))?,
            cipher: XChaCha20Poly1305::new(key.into()),
            stats: Stats::default(),
            base: Stats::default(),
            generation: 0,
            archive: None,
            session: Zeroizing::new(Vec::new()),
            opening: Opening::default(),
            uncertain: false,
            #[cfg(test)]
            fault: None,
        };
        let mut root = Root::default();
        if !create {
            match &state.medium {
                Medium::File(file) => {
                    let mut file = file.try_clone()?;
                    let mut remaining = file.metadata()?.len();
                    state.opening.hot_read_bytes = remaining;
                    while remaining != 0 {
                        let mut len = [0; 4];
                        file.read_exact(&mut len)?;
                        let size = u32::from_le_bytes(len) as usize;
                        ensure!(
                            (44..=MAX_FRAME).contains(&size) && size as u64 <= remaining,
                            "incomplete frame"
                        );
                        let mut data = vec![0; size];
                        data[..4].copy_from_slice(&len);
                        file.read_exact(&mut data[4..])?;
                        state.read(&data, history, false)?;
                        remaining -= size as u64;
                    }
                    file.sync_all()?;
                }
                Medium::Table(_) | Medium::Preview(_) => {
                    let tx = state.read_tx()?;
                    let tip = if segmented {
                        let head = tx.open_table(HEAD)?;
                        if let Some(record) = head.get(SNAPSHOT)? {
                            state.opening.checkpoint_bytes = record.value().len() as u64;
                            let cut: Checkpoint = decode(&unseal(
                                &state.cipher,
                                &state.snapshot_aad,
                                record.value(),
                            )?)?;
                            ensure!(
                                cut.generation > 0
                                    && cut.stats.commits > 0
                                    && !cut.session.is_empty(),
                                "invalid checkpoint"
                            );
                            state.anchor = *blake3::hash(record.value()).as_bytes();
                            state.chain = cut.chain;
                            state.base = cut.stats;
                            state.stats = cut.stats;
                            state.generation = cut.generation;
                            state.session = Zeroizing::new(cut.session);
                            history.reset(cut.prefix);
                            root = cut.root;
                        }
                        let tag = head.get(TIP)?.context("missing hot tip")?;
                        Some(decode::<(Stats, Id, Id)>(&unseal(
                            &state.cipher,
                            &state.tip_aad,
                            tag.value(),
                        )?)?)
                    } else {
                        None
                    };
                    let table = tx.open_table(TABLE)?;
                    for pair in table.iter()? {
                        let (key, value) = pair?;
                        ensure!(key.value() == state.stats.commits, "batch sequence");
                        state.read(value.value(), history, segmented)?;
                    }
                    if let Some(expected) = tip {
                        ensure!(
                            expected == (state.stats, state.chain, state.anchor),
                            "missing or mismatched journal suffix"
                        );
                    }
                    state.opening.hot_read_bytes = state.counts.read.load(Ordering::Relaxed);
                }
            }
            ensure!(!state.session.is_empty(), "missing profile");
            state.opening.replay = state.tail();
        }
        if segmented {
            let archive = Archive::open(path, access, key, binding, root)?;
            state.opening.archive_read_bytes = archive.reads().bytes;
            state.archive = Some(archive);
        }
        Ok(state)
    }

    fn read(&mut self, data: &[u8], history: &mut History, segmented: bool) -> Result<()> {
        ensure!(
            if segmented {
                self.tail().commits < CUT_COMMITS && self.tail().sealed_bytes < CUT_BYTES
            } else {
                self.stats.sealed_bytes + data.len() as u64 <= LEGACY_LIMIT
            },
            "tail capacity"
        );
        let body = unseal(&self.cipher, &self.chain, data)?;
        match decode::<Batch>(&body)? {
            Batch::Start(bytes) => {
                ensure!(
                    self.stats.commits == 0 && !bytes.is_empty(),
                    "duplicate start"
                );
                self.session = Zeroizing::new(bytes);
            }
            Batch::Change {
                incoming,
                outgoing,
                session,
            } => {
                ensure!(
                    !self.session.is_empty()
                        && !session.is_empty()
                        && incoming.len() <= crate::MAX_ITEMS
                        && (!incoming.is_empty() || outgoing.is_some()),
                    "bad change"
                );
                for row in incoming {
                    history.insert_received(row)?;
                }
                if let Some(sent) = outgoing {
                    history.insert_sent(sent)?;
                }
                self.session = Zeroizing::new(session);
            }
            Batch::Ack(ack) => history.finish(ack)?,
        }
        (self.stats, self.chain) = self.next(data)?;
        Ok(())
    }

    fn next(&self, data: &[u8]) -> Result<(Stats, Id)> {
        Ok((
            Stats {
                commits: self
                    .stats
                    .commits
                    .checked_add(1)
                    .context("counter exhausted")?,
                sealed_bytes: self
                    .stats
                    .sealed_bytes
                    .checked_add(data.len() as u64)
                    .context("byte count overflow")?,
            },
            *blake3::hash(data).as_bytes(),
        ))
    }

    pub fn append(&mut self, batch: &Batch) -> Result<()> {
        ensure!(!self.uncertain, "reopen required");
        let frame = seal(&self.cipher, &self.chain, batch)?;
        let next = self.next(&frame)?;
        ensure!(
            if self.archive.is_some() {
                !self.due()
            } else {
                next.0.sealed_bytes <= LEGACY_LIMIT
            },
            "tail capacity"
        );
        self.uncertain = true;
        #[cfg(test)]
        if matches!(self.fault, Some(Fault::BeforeWrite)) {
            anyhow::bail!("injected write failure");
        }
        match &mut self.medium {
            Medium::Preview(_) => anyhow::bail!("read-only conversation"),
            Medium::File(file) => {
                file.write_all(&frame)?;
                #[cfg(test)]
                if matches!(self.fault, Some(Fault::BeforeSync)) {
                    anyhow::bail!("injected before sync");
                }
                file.sync_all()?;
            }
            Medium::Table(db) => {
                let mut tx = db.begin_write()?;
                tx.set_durability(Durability::Immediate)?;
                {
                    let mut table = tx.open_table(TABLE)?;
                    ensure!(
                        table
                            .insert(self.stats.commits, frame.as_slice())?
                            .is_none(),
                        "existing commit"
                    );
                }
                if self.archive.is_some() {
                    let tag = seal(&self.cipher, &self.tip_aad, &(next.0, next.1, self.anchor))?;
                    tx.open_table(HEAD)?.insert(TIP, tag.as_slice())?;
                }
                tx.commit()?;
            }
        }
        #[cfg(test)]
        if matches!(self.fault, Some(Fault::AfterSync)) {
            anyhow::bail!("injected unknown outcome");
        }
        (self.stats, self.chain) = next;
        if let Batch::Ack(ack) = batch
            && let Some(job) = &mut self.packing
            && ack.number <= job.prefix.sent.number
        {
            job.late.insert(ack.number, ack.clone());
        }
        if let Batch::Start(session) | Batch::Change { session, .. } = batch {
            self.session = Zeroizing::new(session.clone());
        }
        self.uncertain = false;
        Ok(())
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn tail(&self) -> Stats {
        Stats {
            commits: self.stats.commits - self.base.commits,
            sealed_bytes: self.stats.sealed_bytes - self.base.sealed_bytes,
        }
    }

    pub fn due(&self) -> bool {
        self.archive.is_some()
            && (self.tail().commits >= CUT_COMMITS || self.tail().sealed_bytes >= CUT_BYTES)
    }

    fn read_tx(&self) -> Result<redb::ReadTransaction> {
        match &self.medium {
            Medium::Table(db) => Ok(db.begin_read()?),
            Medium::Preview(db) => Ok(db.begin_read()?),
            _ => anyhow::bail!("missing transactional store"),
        }
    }

    pub fn preview_cache(&self) -> Option<(u64, usize)> {
        let Medium::Preview(db) = &self.medium else {
            return None;
        };
        let stats = db.cache_stats();
        (stats.read_misses() > 0).then_some((stats.read_misses(), stats.used_bytes()))
    }

    pub fn view(&self) -> Result<View<'_>> {
        Ok(self
            .archive
            .as_ref()
            .context("missing archive")?
            .view(self.read_tx()?))
    }

    pub fn running(&self) -> bool {
        self.packing.is_some()
    }

    pub fn begin(&mut self, history: &History) -> Result<bool> {
        ensure!(!self.uncertain, "reopen required");
        let archive = self.archive.as_ref().context("segmented layout required")?;
        if self.running()
            || (history.sent.is_empty() && history.received.is_empty() && history.late.is_empty())
        {
            return Ok(false);
        }
        let Medium::Table(db) = &self.medium else {
            anyhow::bail!("missing transactional store")
        };
        let snapshot = history.clone();
        let archive = archive.clone();
        let tx = db.begin_read()?;
        #[cfg(test)]
        let hold = self.hold.take();
        // One immutable, bounded prefix. No redb write transaction or
        // mutable session is lent to this thread.
        let worker = std::thread::Builder::new()
            .name("kg-archive".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some(rx) = hold {
                    rx.recv()?;
                }
                archive.view(tx).prepare(&snapshot)
            })?;
        self.packing = Some(Packing {
            worker,
            stats: self.stats,
            prefix: history.prefix(),
            chain: self.chain,
            session: self.session.clone(),
            late: Default::default(),
        });
        Ok(true)
    }

    // Only the owner can publish a result. Until commit, readers still use
    // the old root, even if the worker has synced a new extent.
    pub fn finish(&mut self, history: &mut History) -> Result<bool> {
        ensure!(!self.uncertain, "reopen required");
        let Some(mut job) = self.packing.take() else {
            return Ok(false);
        };
        let mut prepared = job
            .worker
            .join()
            .map_err(|_| anyhow::anyhow!("archive worker panicked"))??;
        let Medium::Table(db) = &self.medium else {
            anyhow::bail!("missing transactional store")
        };
        let generation = self
            .generation
            .checked_add(1)
            .context("checkpoint counter exhausted")?;
        let checkpoint = Checkpoint {
            generation,
            prefix: job.prefix,
            root: prepared.root,
            stats: job.stats,
            chain: job.chain,
            session: std::mem::take(&mut *job.session),
        };
        let data = seal(&self.cipher, &self.snapshot_aad, &checkpoint)?;
        let anchor = *blake3::hash(&data).as_bytes();
        let tip = seal(
            &self.cipher,
            &self.tip_aad,
            &(self.stats, self.chain, anchor),
        )?;
        self.uncertain = true;
        let mut tx = db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        // Newer batches are still chained to the last frozen frame. Keep
        // their exact bytes and anchor the new checkpoint separately.
        tx.open_table(TABLE)?
            .retain(|n, _| n >= job.stats.commits)?;
        prepared.apply(&tx)?;
        {
            let mut head = tx.open_table(HEAD)?;
            head.insert(SNAPSHOT, data.as_slice())?;
            head.insert(TIP, tip.as_slice())?;
        }
        #[cfg(test)]
        if matches!(self.fault, Some(Fault::BeforeInstall)) {
            anyhow::bail!("before install");
        }
        tx.commit()?;
        #[cfg(test)]
        if matches!(self.fault, Some(Fault::AfterInstall)) {
            anyhow::bail!("after install");
        }
        self.archive
            .as_mut()
            .context("missing archive")?
            .install(prepared.root);
        self.collection = prepared.stats;
        self.base = job.stats;
        self.generation = generation;
        self.anchor = anchor;
        history.rebase(job.prefix, job.late)?;
        self.uncertain = false;
        Ok(true)
    }

    pub fn checkpoint(&mut self, history: &mut History) -> Result<()> {
        self.finish(history)?;
        if self.begin(history)? {
            self.finish(history)?;
        }
        Ok(())
    }

    pub fn rotate(&mut self, history: &mut History) -> Result<()> {
        if self.archive.is_none() {
            return Ok(());
        }
        if self
            .packing
            .as_ref()
            .is_some_and(|job| job.worker.is_finished())
            || self.due()
        {
            self.finish(history)?;
        }
        if self.due() {
            // A large frame can cross both watermarks in one step. The hard
            // replay bound takes precedence over hiding preparation latency.
            self.checkpoint(history)?;
        }
        if !self.running()
            && (self.tail().commits >= CUT_COMMITS * 3 / 4
                || self.tail().sealed_bytes >= CUT_BYTES * 3 / 4)
        {
            self.begin(history)?;
        }
        Ok(())
    }

    pub fn compact(&mut self) -> Result<u64> {
        ensure!(
            !self.uncertain && !self.running() && self.archive.is_some(),
            "store not idle"
        );
        let Medium::Table(db) = &mut self.medium else {
            anyhow::bail!("missing database")
        };
        // Explicit idle maintenance only. Never opens or copies the sidecar.
        let before = self.counts.written.load(Ordering::Relaxed);
        self.uncertain = true;
        db.compact()?;
        self.uncertain = false;
        Ok(self.counts.written.load(Ordering::Relaxed) - before)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Some(job) = self.packing.take() {
            // An uninstalled sidecar suffix is unreachable. The full journal
            // remains durable and can be reopened without this preparation.
            let _ = job.worker.join();
        }
    }
}
