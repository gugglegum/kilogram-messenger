//! Segmented uses a bounded journal plus a lazy immutable archive.
//! Journal and Redb retain the original replay-all layout as controls.
pub(crate) mod append;
mod joint;
mod splice;
mod tail;
use crate::{
    Batch, History, Id, Prefix, SavedProof,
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
// Length, XChaCha20 nonce and authentication tag.
pub(crate) const FRAME_OVERHEAD: usize = 4 + 24 + 16;
const CUT_BYTES: u64 = 1024 * 1024;
// One start record, a complete receive window and its proof batch.
const CUT_COMMITS: u64 = crate::MAX_ITEMS as u64 + 2;
const TABLE: TableDefinition<u64, &[u8]> = TableDefinition::new("kilogram2.batches.1");
const HEAD: TableDefinition<&[u8], &[u8]> = TableDefinition::new("kilogram2.head.2");
const TIP: u8 = 0;
const SNAPSHOT: u8 = 1;
const SERVICED: u8 = 2;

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

pub(crate) struct ProfileDb {
    pub log: append::Log,
    pub db: store_io::Shared,
    pub counts: Arc<store_io::Counts>,
}

enum Medium {
    Preview(redb::ReadOnlyDatabase),
    File(File),
    Table(store_io::Shared),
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
    pub unpublished_bytes: u64,
}

/// Successful logical appends since open, excluding the initial key setup.
/// The difference to the file adapter is the cost of generation transfers.
#[derive(Clone, Copy, Default, Debug, Serialize)]
pub struct JournalCost {
    pub text: u64,
    pub requests: u64,
    pub signatures: u64,
    pub wire_suffixes: u64,
    pub wire_digests: u64,
    pub session_changes: u64,
    pub receipts: u64,
    pub encoding: u64,
    pub protection: u64,
    pub prefix_saved: u64,
    pub session_saved: u64,
    pub prekey_messages: u64,
}

impl JournalCost {
    fn account(&mut self, batch: &Batch, frame: usize, next_len: usize) {
        let body = (frame - FRAME_OVERHEAD) as u64;
        match batch {
            Batch::Start(_) => return,
            Batch::Acks(_) | Batch::Range(_) => self.receipts += body,
            Batch::Change {
                incoming,
                outgoing,
                session,
            } => {
                let text = incoming.iter().map(|r| r.text.len()).sum::<usize>()
                    + outgoing.iter().map(|r| r.text.len()).sum::<usize>();
                let requests = (incoming.len() + outgoing.len()) * size_of::<crate::Request>();
                let signatures = incoming.iter().map(|r| r.signature.len()).sum::<usize>()
                    + outgoing.iter().map(|r| r.signature.len()).sum::<usize>();
                let wires = outgoing.iter().map(|r| r.bytes.len()).sum::<usize>();
                let digests = incoming.len() * size_of::<Id>();
                self.text += text as u64;
                self.requests += requests as u64;
                self.signatures += signatures as u64;
                self.wire_suffixes += wires as u64;
                self.wire_digests += digests as u64;
                self.session_changes += session.change.len() as u64;
                self.encoding += body
                    - (text + requests + signatures + wires + digests + session.change.len())
                        as u64;
                self.prefix_saved += outgoing.iter().map(|r| u64::from(r.copied)).sum::<u64>();
                self.session_saved +=
                    (next_len - session.prefix - session.suffix - session.change.len()) as u64;
                self.prekey_messages += outgoing.iter().filter(|r| r.kind == 0).count() as u64;
            }
        }
        self.protection += 2 * FRAME_OVERHEAD as u64;
    }
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    cleanup: crate::archive::Cleanup,
    wire_window: Vec<u8>,
    inline: crate::archive::Inline,
    credit: u64,
    generation: u64,
    prefix: Prefix,
    root: Root,
    chain: Id,
    stats: Stats,
    session: Vec<u8>,
}

// The session library owns the pickle format. Keep it opaque and save
// just one exact splice relative to the preceding authenticated state.
#[derive(Serialize, Deserialize)]
pub(crate) struct SnapshotEdit {
    prefix: usize,
    suffix: usize,
    change: Vec<u8>,
}

impl SnapshotEdit {
    fn apply(&self, base: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        ensure!(
            self.prefix
                .checked_add(self.suffix)
                .is_some_and(|n| n <= base.len()),
            "bad snapshot edit"
        );
        let mut next = Zeroizing::new(base[..self.prefix].to_vec());
        splice::expand(&self.change, &mut next)?;
        next.extend_from_slice(&base[base.len() - self.suffix..]);
        ensure!(
            !next.is_empty() && next.len() <= MAX_FRAME,
            "invalid session"
        );
        Ok(next)
    }
}

impl Drop for SnapshotEdit {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.change);
    }
}

struct Packing {
    worker: std::thread::JoinHandle<Result<Prepared>>,
    wire_window: Vec<u8>,
    prefix: Prefix,
    stats: Stats,
    chain: Id,
    session: Zeroizing<Vec<u8>>,
    late: std::collections::HashMap<u64, crate::Receipt>,
}

pub(crate) struct Store {
    pub(crate) counts: Arc<store_io::Counts>,
    pub(crate) journal_counts: Arc<store_io::Counts>,
    logs: Option<tail::Files>,
    anchor: Id,
    joint: joint::Joint,
    base_chain: Id,
    packing: Option<Packing>,
    pub collection: Collection,
    pub journal_cost: JournalCost,
    pub credit: u64,
    path: std::path::PathBuf,
    namespace: Id,
    shared: bool,
    log: Option<append::Log>,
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
    InterruptedExtension(usize),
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
    seal_payload(cipher, aad, &payload)
}

fn seal_payload(cipher: &XChaCha20Poly1305, aad: &Id, payload: &[u8]) -> Result<Vec<u8>> {
    let len = payload.len() + FRAME_OVERHEAD;
    ensure!(len <= MAX_FRAME, "record too large");
    let mut frame = Vec::with_capacity(len);
    frame.extend_from_slice(&(len as u32).to_le_bytes());
    let mut nonce = [0; 24];
    getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("nonce generation"))?;
    frame.extend_from_slice(&nonce);
    frame.extend(
        cipher
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: payload, aad })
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
        (FRAME_OVERHEAD..=MAX_FRAME).contains(&data.len())
            && data[..4] == (data.len() as u32).to_le_bytes(),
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
        shared_db: Option<ProfileDb>,
    ) -> Result<Self> {
        let shared = shared_db.is_some();
        let log = shared_db.as_ref().map(|p| p.log.clone());
        let counts = shared_db
            .as_ref()
            .map(|p| p.counts.clone())
            .unwrap_or_default();
        let read_start = counts.read.load(Ordering::Relaxed);
        let segmented = engine == Engine::Segmented;
        let create = access == Access::Create;
        ensure!(
            segmented || access != Access::Browse,
            "preview requires segmented profile"
        );
        // Even a not-yet-checkpointed journal must not be writable by the
        // replay-all engine. Its writer would omit the authenticated tip.
        let binding = if segmented {
            crate::digest(&("kilogram.segmented.hot.8", binding, shared))?
        } else {
            binding
        };
        let locator = Zeroizing::new(blake3::derive_key("kilogram.segmented.locator.1", key));
        let slot = blake3::keyed_hash(&locator, &binding);
        let sidecar = if shared {
            let dir = path.with_added_extension("chats");
            if create {
                match std::fs::create_dir(&dir) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(err.into()),
                }
            }
            ensure!(
                dir.symlink_metadata()?.is_dir(),
                "missing conversation directory"
            );
            dir.join(slot.to_hex().as_str())
        } else {
            path.to_owned()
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
            Engine::Segmented if shared => {
                Medium::Table(shared_db.context("missing profile database")?.db)
            }
            Engine::Segmented if access == Access::Browse => Medium::Preview(
                Database::builder()
                    .set_cache_size(4 * 1024 * 1024)
                    .open_read_only(path)?,
            ),
            Engine::Segmented => Medium::Table(store_io::Shared::new(store_io::open(
                path,
                create,
                counts.clone(),
            )?)),
            Engine::Redb if create => Medium::Table(store_io::Shared::new(
                Database::builder().create_file(File::create_new(path)?)?,
            )),
            Engine::Redb => Medium::Table(store_io::Shared::new(Database::open(path)?)),
        };
        let mut state = Self {
            medium,
            log,
            packing: None,
            collection: Collection::default(),
            journal_cost: JournalCost::default(),
            credit: 0,
            path: path.to_owned(),
            namespace: *slot.as_bytes(),
            shared,
            #[cfg(test)]
            hold: None,
            counts,
            journal_counts: Arc::default(),
            logs: None,
            anchor: binding,
            base_chain: binding,
            joint: Default::default(),
            chain: binding,
            snapshot_aad: crate::digest(&("kilogram.segmented.snapshot.1", binding))?,
            tip_aad: append::tip_aad(*slot.as_bytes())?,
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
        // Take the journal lease before obtaining a read transaction. This
        // prevents an overlapping writer from installing a different root
        // between the snapshot read and selecting a journal slot.
        let files = if segmented {
            Some(tail::Files::open(
                &sidecar,
                access,
                state.journal_counts.clone(),
            )?)
        } else {
            None
        };
        let mut inline = shared.then(std::collections::BTreeMap::new);
        let mut cleanup = crate::archive::Cleanup::default();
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
                            (FRAME_OVERHEAD..=MAX_FRAME).contains(&size)
                                && size as u64 <= remaining,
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
                    let snapshot = state.snapshot()?;
                    let tip = if segmented {
                        if let Some(record) = snapshot.lookup(&state.head_key(SNAPSHOT))? {
                            state.opening.checkpoint_bytes = record.len() as u64;
                            let cut: Checkpoint =
                                decode(&unseal(&state.cipher, &state.snapshot_aad, &record)?)?;
                            ensure!(
                                cut.generation > 0
                                    && cut.stats.commits > 0
                                    && !cut.session.is_empty(),
                                "invalid checkpoint"
                            );
                            state.anchor = *blake3::hash(&record).as_bytes();
                            state.credit = if let Some(tag) =
                                snapshot.lookup(&state.head_key(SERVICED))?
                            {
                                let aad =
                                    crate::digest(&("kilogram.segmented.service.1", state.anchor))?;
                                ensure!(
                                    decode::<u64>(&unseal(&state.cipher, &aad, &tag)?)?
                                        == cut.generation,
                                    "invalid service record"
                                );
                                0
                            } else {
                                cut.credit
                            };
                            state.chain = cut.chain;
                            state.base_chain = cut.chain;
                            state.base = cut.stats;
                            state.stats = cut.stats;
                            state.generation = cut.generation;
                            state.session = Zeroizing::new(cut.session);
                            history.reset(cut.prefix);
                            ensure!(
                                cut.wire_window.len() <= crate::WIRE_WINDOW,
                                "invalid wire window"
                            );
                            history.wire_window = cut.wire_window;
                            cleanup = cut.cleanup;
                            root = cut.root;
                            inline = cut.inline;
                        }
                        let tag = snapshot
                            .lookup(&state.head_key(TIP))?
                            .context("missing hot tip")?;
                        Some(decode::<(Stats, Id, Id, joint::Joint)>(&unseal(
                            &state.cipher,
                            &state.tip_aad,
                            &tag,
                        )?)?)
                    } else {
                        None
                    };
                    if let Some((base, chain, anchor, pieces)) = tip {
                        state.joint = pieces;
                        ensure!(
                            (base, chain, anchor) == (state.stats, state.chain, state.anchor),
                            "missing or mismatched checkpoint"
                        );
                    } else {
                        let table = snapshot.tx.open_table(TABLE)?;
                        for pair in table.iter()? {
                            let (key, value) = pair?;
                            ensure!(key.value() == state.stats.commits, "batch sequence");
                            state.read(value.value(), history, false)?;
                        }
                    }
                    state.opening.hot_read_bytes =
                        state.counts.read.load(Ordering::Relaxed) - read_start;
                }
            }
        }
        if segmented {
            state.open_tail(files.context("missing journal")?, access, history)?;
        }
        if !create {
            ensure!(!state.session.is_empty(), "missing profile");
            state.opening.replay = state.tail();
        }
        if segmented {
            let mut archive = Archive::open(&sidecar, access, key, binding, root)?;
            archive.recover_spool(history.base.sent.number, &cleanup, access != Access::Browse)?;
            archive.inline = inline;
            state.opening.archive_read_bytes = archive.reads().bytes;
            state.archive = Some(archive);
        }
        Ok(state)
    }

    fn head_key(&self, tag: u8) -> [u8; 33] {
        append::head_key(self.namespace, tag)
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
                        && incoming.len() <= crate::MAX_ITEMS
                        && outgoing.len() <= crate::MAX_READY
                        && (!incoming.is_empty() || !outgoing.is_empty()),
                    "bad change"
                );
                for row in incoming {
                    let previous = history.prefix().received;
                    history.insert_received(
                        row.expand(
                            previous
                                .number
                                .checked_add(1)
                                .context("incoming exhausted")?,
                            previous.event,
                        )?,
                    )?;
                }
                for sent in outgoing {
                    history.insert_sent(sent)?;
                }
                self.session = session.apply(&self.session)?;
            }
            Batch::Range(saved) => saved.apply(history)?,
            Batch::Acks(acks) => {
                ensure!(
                    (1..=crate::MAX_ITEMS).contains(&acks.len()),
                    "bad receipt batch"
                );
                for ack in acks {
                    ack.apply(history)?;
                }
            }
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

    pub fn snapshot_edit(&self, next: &[u8]) -> Result<SnapshotEdit> {
        ensure!(
            !next.is_empty() && next.len() <= MAX_FRAME,
            "invalid session"
        );
        let old = if self.logs.is_some() {
            self.session.as_slice()
        } else {
            &[]
        };
        let prefix = old.iter().zip(next).take_while(|(a, b)| a == b).count();
        let suffix = old[prefix..]
            .iter()
            .rev()
            .zip(next[prefix..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let edit = SnapshotEdit {
            prefix,
            suffix,
            change: splice::pack(&next[prefix..next.len() - suffix])?,
        };
        ensure!(
            edit.apply(old)?.as_slice() == next,
            "inexact session splice"
        );
        Ok(edit)
    }

    pub fn frozen(&self, base: u64) -> u64 {
        self.packing
            .as_ref()
            .map_or(base, |job| job.prefix.sent.number)
    }

    pub fn proofs(&self, proofs: Vec<crate::Receipt>, base: u64) -> Batch {
        // During archive preparation the next installed checkpoint can
        // advance the base while leaving this batch in the journal.
        let frozen = self.frozen(base);
        Batch::Acks(
            proofs
                .into_iter()
                .map(|ack| {
                    if ack.number > frozen {
                        SavedProof::Hot {
                            number: ack.number,
                            signature: ack.signature,
                        }
                    } else {
                        SavedProof::Full(ack)
                    }
                })
                .collect(),
        )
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
            Medium::Table(_) if self.logs.is_some() => self.journal_append(&frame, next)?,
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

                tx.commit()?;
            }
        }
        #[cfg(test)]
        if matches!(self.fault, Some(Fault::AfterSync)) {
            anyhow::bail!("injected unknown outcome");
        }
        (self.stats, self.chain) = next;
        if let Batch::Range(saved) = batch
            && let Some(job) = &mut self.packing
        {
            for proof in saved.late()? {
                job.late.insert(proof.number, proof);
            }
        }
        if let Batch::Acks(acks) = batch
            && let Some(job) = &mut self.packing
        {
            for proof in acks {
                if let SavedProof::Full(ack) = proof {
                    job.late.insert(ack.number, ack.clone());
                }
            }
        }
        match batch {
            Batch::Start(session) => self.session = Zeroizing::new(session.clone()),
            Batch::Change { session, .. } => self.session = session.apply(&self.session)?,
            Batch::Acks(_) | Batch::Range(_) => {}
        }
        if self.logs.is_some() {
            self.journal_cost
                .account(batch, frame.len(), self.session.len());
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
            Medium::Table(db) => db.begin_read(),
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
            .view(self.snapshot()?.index()))
    }

    pub fn running(&self) -> bool {
        self.packing.is_some()
    }

    pub fn begin(&mut self, history: &History) -> Result<bool> {
        self.begin_edit(history, None)
    }

    pub fn begin_edit(
        &mut self,
        history: &History,
        delete: Option<crate::archive::Deletion>,
    ) -> Result<bool> {
        ensure!(!self.uncertain, "reopen required");
        let archive = self.archive.as_ref().context("segmented layout required")?;
        if self.running()
            || (delete.is_none()
                && history.sent.is_empty()
                && history.received.is_empty()
                && history.late.is_empty())
        {
            return Ok(false);
        }
        ensure!(
            matches!(&self.medium, Medium::Table(_)),
            "missing transactional store"
        );
        let snapshot = history.clone();
        let archive = archive.clone();
        let tx = self.snapshot()?.index();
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
                archive.view(tx).prepare(&snapshot, delete)
            })?;
        self.packing = Some(Packing {
            worker,
            stats: self.stats,
            prefix: history.prefix(),
            wire_window: history.wire_window.clone(),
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
        let pieces = self.pieces()?;
        let begin_bytes = self.counts.written.load(Ordering::Relaxed);
        let begin_pages = self.counts.pages.load(Ordering::Relaxed);
        let (reader, live) = self.snapshot()?.index();
        let patch = prepared.stage(&live, &reader)?;
        drop((live, reader));
        // New objects can reuse old space. Count only the net loss of
        // live object bytes, never cumulative churn of the same pages.
        let credit = self
            .credit
            .saturating_add(prepared.stats.bytes_retired)
            .saturating_sub(prepared.stats.metadata_inserted);
        let checkpoint = Checkpoint {
            cleanup: prepared.cleanup,
            wire_window: job.wire_window,
            inline: prepared.inline.take(),
            credit,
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
            &(job.stats, job.chain, anchor, joint::Joint::default()),
        )?;
        self.uncertain = true;
        self.transfer(job.stats, job.chain, anchor, pieces)?;
        prepared.stats.head_bytes = (data.len() + tip.len() + 2 * self.head_key(TIP).len()) as u64;
        #[cfg(test)]
        if matches!(self.fault, Some(Fault::BeforeInstall)) {
            anyhow::bail!("before install");
        }
        if let Some(log) = &self.log {
            let logged = log.lock()?.append(
                db,
                append::Record::Index {
                    scope: self.namespace,
                    tip,
                    checkpoint: data,
                    patch,
                },
            )?;
            prepared.stats.log_bytes = logged;
            if logged == 0 {
                prepared.stats.folded_bytes =
                    self.counts.written.load(Ordering::Relaxed) - begin_bytes;
            }
        } else {
            let mut objects = crate::archive::Objects::new();
            patch.merge(&mut objects)?;
            let mut tx = db.begin_write()?;
            tx.set_durability(Durability::Immediate)?;
            crate::archive::publish(&tx, &objects)?;
            {
                let mut head = tx.open_table(HEAD)?;
                head.remove(self.head_key(SERVICED).as_slice())?;
                head.insert(self.head_key(SNAPSHOT).as_slice(), data.as_slice())?;
                head.insert(self.head_key(TIP).as_slice(), tip.as_slice())?;
            }
            tx.commit()?;
        }
        #[cfg(test)]
        if matches!(self.fault, Some(Fault::AfterInstall)) {
            anyhow::bail!("after install");
        }
        let archive = self.archive.as_mut().context("missing archive")?;
        archive.install(prepared.root)?;
        archive.recover_spool(job.prefix.sent.number, &checkpoint.cleanup, true)?;
        archive.inline = checkpoint.inline;
        self.logs
            .as_ref()
            .context("missing journal")?
            .clear(self.generation)?;
        self.credit = credit;
        // Profile-wide counter. Isolate other writers in the accounting probe.
        prepared.stats.install_writes = self.counts.written.load(Ordering::Relaxed) - begin_bytes;
        prepared.stats.install_page_bytes = self.counts.pages.load(Ordering::Relaxed) - begin_pages;
        self.collection = prepared.stats;
        self.base = job.stats;
        self.base_chain = job.chain;
        self.joint = Default::default();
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

    pub fn rotate(&mut self, history: &mut History, sends: usize) -> Result<()> {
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
        if history.sent.len() + sends > crate::MAX_ITEMS {
            self.finish(history)?;
        }
        if self.due() || history.late.len() >= 4096 || history.sent.len() + sends > crate::MAX_ITEMS
        {
            // A large frame can cross both watermarks in one step. The hard
            // replay bound takes precedence over hiding preparation latency.
            self.checkpoint(history)?;
        }
        if !self.running()
            // Leave up to one receive window in the durable log. A proof
            // can settle it in place. Offline sends still force a spill.
            && ((history.outstanding.is_empty() && self.tail().commits >= 192)
                || (history.outstanding.is_empty() && history.sent.len()>=192 && sends!=0)
                || self.tail().sealed_bytes >= CUT_BYTES * 3 / 4)
        {
            self.begin(history)?;
        }
        Ok(())
    }

    pub fn alone(&self) -> bool {
        matches!(&self.medium,Medium::Table(db) if db.alone(self.shared))
    }

    pub fn metadata_len(&self) -> Result<u64> {
        Ok(self.path.metadata()?.len())
    }

    pub fn compact(&mut self) -> Result<u64> {
        ensure!(
            !self.uncertain && !self.running() && self.archive.is_some(),
            "store not idle"
        );
        let Medium::Table(db) = &self.medium else {
            anyhow::bail!("missing database")
        };
        ensure!(self.alone(), "profile is busy");
        let before = self.counts.written.load(Ordering::Relaxed);
        self.consolidate()?;
        let mut db = db.exclusive(self.shared)?;
        // Explicit idle maintenance only. Never copies the history.
        self.uncertain = true;
        if self.credit > 0 {
            // Reserve this generation's single attempt. A crash during
            // compaction may defer savings but must never trigger a loop.
            let aad = crate::digest(&("kilogram.segmented.service.1", self.anchor))?;
            let tag = seal(&self.cipher, &aad, &self.generation)?;
            let tx = db.begin_write()?;
            tx.open_table(HEAD)?
                .insert(self.head_key(SERVICED).as_slice(), tag.as_slice())?;
            tx.commit()?;
            self.credit = 0;
        }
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
