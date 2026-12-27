//! Immutable, encrypted blocks and path-copied ordered pages. The authenticated
//! root and committed byte boundary live together in the hot transaction.
//! No archive scan, per-generation directory or unbounded in-memory manifest.
use std::{cell::Cell, collections::BTreeMap, fs::File, path::Path, sync::Arc};

mod blocks;
#[cfg(not(feature = "redb-control"))]
mod linked;
#[cfg(not(feature = "redb-control"))]
pub(crate) use linked::{Hot, Linked};
mod outbox;
mod requests;
use anyhow::{Context, Result, bail, ensure};
use blocks::Sidecar;
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
pub(crate) use outbox::Cleanup;
#[cfg(feature = "redb-control")]
use redb::{ReadTransaction, TableDefinition, WriteTransaction};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use super::{History, StoredIncoming};
use crate::experimental::store::{Access, FRAME_OVERHEAD, seal, unseal};
use crate::{Delivery, Envelope, Id, Receipt, Record, Request, decode};

// Sealed pages and request runs are immutable until replaced.
// Their keys are the hashes embedded in the authenticated parent.
#[cfg(feature = "redb-control")]
pub(crate) const OBJECTS: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("kilogram2.objects.1");

// Very small indices fit beside the checkpoint. Promotion is one-way,
// bounded and atomic. Once paged, only touched paths are rewritten.
#[cfg(feature = "redb-control")]
const INLINE_BUDGET: usize = 6 * 1024;
pub(crate) type Inline = Option<BTreeMap<Id, Vec<u8>>>;

const ORDER: usize = 64;
const BLOCK: usize = 32 * 1024;
const MAX_RECORD: usize = 128 * 1024;
const MAX_DEPTH: u8 = 32;

#[cfg(not(feature = "redb-control"))]
mod native;
#[cfg(not(feature = "redb-control"))]
type Addr = Link;
#[cfg(feature = "redb-control")]
type Addr = Id;
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Link {
    at: u64,
    size: u32,
    hash: Id,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Root {
    page: Option<Addr>,
    #[cfg(not(feature = "redb-control"))]
    index_end: u64,
    #[cfg(not(feature = "redb-control"))]
    slot: u8,
    requests: Option<Addr>,
    first_new: u64,
    end: u64,
    last: Option<Link>,
    retired: Option<Link>,
}

// A child key is the maximum key in that subtree. Text blocks are indexed
// by the last ordinal, so a lower_bound locates one block in one direction.
#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq, Serialize, Deserialize)]
enum Key {
    Sent(u64),
    Received(u64),
    Pending(u64),
    Proof(u64),
}

#[derive(Clone, Serialize, Deserialize)]
enum Value {
    Block(Link),
    Pending(Box<outbox::Segment>),
    // Number is the index key. Event and envelope IDs are already in the
    // immutable row, including its local deletion marker.
    Proof(Vec<u8>),
    Span(u64, crate::RangeReceipt),
}

#[derive(Serialize, Deserialize)]
enum Page {
    Branch(Vec<(Key, Addr)>),
    Leaf(Vec<(Key, Value)>),
}

#[derive(Default, Clone, Copy, Serialize)]
pub struct Reads {
    pub pages: u64,
    pub blocks: u64,
    pub block_expansions: u64,
    pub envelopes: u64,
    pub bytes: u64,
}

#[derive(Clone)]
pub(crate) struct Archive {
    #[cfg(not(feature = "redb-control"))]
    index: Arc<native::Index>,
    file: Arc<Sidecar>,
    spool: Arc<outbox::Spool>,
    cache: requests::Cache,
    last_block: std::cell::RefCell<Option<Decoded>>,
    pub inline: Inline,
    cipher: XChaCha20Poly1305,
    binding: Id,
    root: Root,
    reads: Cell<Reads>,
}

pub(crate) struct View<'a> {
    archive: &'a Archive,
    #[cfg(feature = "redb-control")]
    tx: ReadTransaction,
    #[cfg(feature = "redb-control")]
    live: Arc<Objects>,
}

#[derive(Default, Debug, Clone, Copy, Serialize)]
pub struct Collection {
    pub history_appended: u64,
    pub history_retired: u64,
    pub metadata_inserted: u64,
    pub proof_entries: u64,
    pub proof_bytes: u64,
    pub paged_values: u64,
    pub object_keys: u64,
    pub head_bytes: u64,
    pub install_writes: u64,
    pub install_page_bytes: u64,
    pub log_bytes: u64,
    #[cfg(not(feature = "redb-control"))]
    pub native_index: u64,
    pub folded_bytes: u64,
    pub proof_leaf_bytes: u64,
    pub tree_bytes: u64,
    pub request_runs: u64,
    pub root_merges: u64,
    pub run_merges: u64,
    pub outbox_written: u64,
    pub outbox_reclaimed: u64,
    pub inline_bytes: u64,
    pub pages_retired: u64,
    pub envelopes_retired: u64,
    pub bytes_retired: u64,
}

pub(crate) struct Prepared {
    pub cleanup: Cleanup,
    pub root: Root,
    pub inline: Inline,
    insert: Vec<(Id, Vec<u8>)>,
    retire: Vec<Addr>,
    pub stats: Collection,
}

// Index objects are already sealed. Their content addresses are recoverable
// from the frames, so only removals need explicit keys in the append log.
#[cfg(feature = "redb-control")]
pub(crate) use control::*;
#[cfg(feature = "redb-control")]
mod control {
    use super::*;
    pub(crate) type Objects = BTreeMap<Id, Option<Arc<Vec<u8>>>>;

    #[derive(Default, Serialize, Deserialize)]
    pub(crate) struct Patch {
        pub added: Vec<Vec<u8>>,
        pub removed: Vec<Id>,
    }

    impl Prepared {
        pub fn stage(&mut self, live: &Objects, tx: &ReadTransaction) -> Result<Patch> {
            for hash in &self.retire {
                let removed = match &mut self.inline {
                    Some(index) => index.remove(hash).context("missing inline object")?,
                    None => bytes(live, tx, hash)?,
                };
                ensure!(
                    blake3::hash(&removed).as_bytes() == hash,
                    "corrupt retired object"
                );
                self.stats.bytes_retired += removed.len() as u64;
                self.stats.pages_retired += 1;
            }
            let removed = if self.inline.is_none() {
                std::mem::take(&mut self.retire)
            } else {
                Vec::new()
            };
            self.stats.metadata_inserted = self.insert.iter().map(|(_, b)| b.len() as u64).sum();
            if let Some(index) = &mut self.inline {
                let size = index.values().map(|b| b.len() + 36).sum::<usize>()
                    + self.insert.iter().map(|(_, b)| b.len() + 36).sum::<usize>();
                if size <= INLINE_BUDGET {
                    for (id, bytes) in self.insert.drain(..) {
                        ensure!(index.insert(id, bytes).is_none(), "duplicate inline object");
                    }
                    self.stats.inline_bytes = size as u64;
                    return Ok(Patch::default());
                }
                self.insert
                    .extend(self.inline.take().context("missing inline metadata")?);
            }
            self.stats.paged_values = self.insert.iter().map(|(_, b)| b.len() as u64).sum();
            self.stats.object_keys = 32 * self.insert.len() as u64;
            Ok(Patch {
                added: self.insert.drain(..).map(|(_, b)| b).collect(),
                removed,
            })
        }
    }

    pub(super) fn bytes(live: &Objects, tx: &ReadTransaction, hash: &Id) -> Result<Vec<u8>> {
        if let Some(entry) = live.get(hash) {
            return Ok(entry
                .as_ref()
                .context("retired archive object")?
                .as_ref()
                .clone());
        }
        let table = tx.open_table(OBJECTS)?;
        Ok(table
            .get(hash.as_slice())?
            .context("missing archive object")?
            .value()
            .to_vec())
    }

    pub(crate) fn publish(tx: &WriteTransaction, live: &Objects) -> Result<()> {
        if live.is_empty() {
            return Ok(());
        }
        let mut objects = tx.open_table(OBJECTS)?;
        for (hash, value) in live {
            if let Some(bytes) = value {
                ensure!(
                    objects.insert(hash.as_slice(), bytes.as_slice())?.is_none(),
                    "duplicate object"
                );
            } else {
                let old = objects
                    .remove(hash.as_slice())?
                    .context("missing retired object")?;
                ensure!(
                    blake3::hash(old.value()).as_bytes() == hash,
                    "corrupt retired object"
                );
            }
        }
        Ok(())
    }

    impl Patch {
        pub fn merge(self, live: &mut Objects) -> Result<()> {
            for hash in self.removed {
                match live.remove(&hash) {
                    Some(Some(_)) => {}
                    Some(None) => bail!("already retired"),
                    None => {
                        live.insert(hash, None);
                    }
                }
            }
            for bytes in self.added {
                ensure!(bytes.len() <= MAX_RECORD, "large index object");
                let hash = *blake3::hash(&bytes).as_bytes();
                ensure!(
                    live.insert(hash, Some(Arc::new(bytes))).is_none(),
                    "duplicate index object"
                );
            }
            Ok(())
        }
    }
}
#[derive(Default)]
struct Append {
    #[cfg(not(feature = "redb-control"))]
    index_end: u64,
    run_bytes: u64,
    proof_leaf_bytes: u64,
    tree_bytes: u64,
    merges: u64,
    root_merges: u64,
    spooled: u64,
    reclaimed: u64,
    acked: u64,
    end: u64,
    replace: Option<Link>,
    written: u64,
    last: Option<Link>,
    insert: Vec<(Id, Vec<u8>)>,
    retire: Vec<Addr>,
}

pub(crate) struct Deletion {
    pub sent: bool,
    pub number: u64,
    pub event: Id,
}

type Decoded = (Id, Arc<[Archived]>);

#[derive(Clone)]
pub(crate) enum Archived {
    Live(Record),
    Deleted {
        number: u64,
        request: Request,
        event: Id,
        wire: Id,
    },
}

impl Archived {
    pub fn number(&self) -> u64 {
        match self {
            Self::Live(i) => i.original.row.number,
            Self::Deleted { number, .. } => *number,
        }
    }
    pub fn record(self) -> Result<Record> {
        match self {
            Self::Live(i) => Ok(i),
            // Internal identity only. Empty text is never a valid original.
            Self::Deleted {
                number,
                request,
                event,
                wire,
            } => Ok(Record {
                original: crate::Original {
                    row: crate::Row {
                        number,
                        request,
                        previous: None,
                        text: String::new(),
                    },
                    signature: vec![],
                },
                event,
                wire,
            }),
        }
    }
}

// Only the first position and its predecessor are needed. A deleted row
// retains its event, so the next signature still covers the very same link.
#[derive(Serialize, Deserialize)]
enum StoredRow {
    Live(StoredIncoming),
    Deleted {
        request: Request,
        event: Id,
        wire: Id,
    },
}

impl StoredRow {
    fn new(row: &Record, deleted: bool) -> Self {
        if deleted {
            Self::Deleted {
                request: row.original.row.request,
                event: row.event,
                wire: row.wire,
            }
        } else {
            Self::Live(StoredIncoming {
                request: row.original.row.request,
                text: row.original.row.text.clone(),
                signature: row.original.signature.clone(),
                wire: row.wire,
            })
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Block {
    first: u64,
    previous: Option<Id>,
    rows: Vec<StoredRow>,
}
impl Block {
    fn expand(self) -> Result<Vec<Archived>> {
        let mut previous = self.previous;
        let mut records = Vec::with_capacity(self.rows.len());
        for (i, row) in self.rows.into_iter().enumerate() {
            let number = self
                .first
                .checked_add(i as u64)
                .context("archive position")?;
            match row {
                StoredRow::Live(live) => {
                    let item = live.expand(number, previous)?;
                    let record = Record::new(item.original, item.wire)?;
                    previous = Some(record.event);
                    records.push(Archived::Live(record));
                }
                StoredRow::Deleted {
                    request,
                    event,
                    wire,
                } => {
                    previous = Some(event);
                    records.push(Archived::Deleted {
                        number,
                        request,
                        event,
                        wire,
                    });
                }
            }
        }
        Ok(records)
    }
}

type Edits = BTreeMap<Key, Option<Value>>;
type Children = Vec<(Key, Addr)>;

impl Archive {
    pub fn open(path: &Path, access: Access, key: &Id, binding: Id, root: Root) -> Result<Self> {
        let file = Sidecar::open(path, access, root)?;
        ensure!(
            root.page.is_some() == (root.end != 0),
            "invalid archive boundary"
        );
        let key = Zeroizing::new(blake3::derive_key("kilogram.direct.archive.1", key));
        Ok(Self {
            #[cfg(not(feature = "redb-control"))]
            index: Arc::new(native::Index::open(path, access, root)?),
            file: Arc::new(file),
            spool: Arc::new(outbox::Spool::new(path)),
            cache: requests::Cache::default(),
            last_block: Default::default(),
            inline: None,
            cipher: XChaCha20Poly1305::new((&*key).into()),
            binding,
            root,
            reads: Cell::new(Reads::default()),
        })
    }

    pub(crate) fn discard_unused(&self, _history: &History) -> Result<()> {
        #[cfg(feature = "redb-control")]
        let end = self.root.end;
        #[cfg(not(feature = "redb-control"))]
        let end = self.after_linked(_history)?;
        self.file.rollback(end)
    }

    pub fn outbox_counts(&self) -> Arc<crate::experimental::store_io::Counts> {
        self.spool.counts.clone()
    }
    pub fn recover_spool(&self, sent: u64, cleanup: &Cleanup, writable: bool) -> Result<()> {
        self.spool.recover(sent, cleanup, writable)
    }

    pub fn counts(&self) -> Arc<crate::experimental::store_io::Counts> {
        self.file.counts.clone()
    }
    pub fn reads(&self) -> Reads {
        self.reads.get()
    }
    pub fn install(&mut self, root: Root) -> Result<()> {
        self.last_block.get_mut().take();
        self.file.publish(root)?;
        self.root = root;
        Ok(())
    }

    #[cfg(feature = "redb-control")]
    pub fn view(&self, (tx, live): (ReadTransaction, Arc<Objects>)) -> View<'_> {
        View {
            archive: self,
            tx,
            live,
        }
    }

    fn load_block(&self, link: Link) -> Result<Arc<[Archived]>> {
        ensure!(link.at < self.root.end, "invalid archive link");
        let bytes = self.file.read(link)?;
        let len = bytes.len();
        let mut reads = self.reads.get();
        reads.bytes += len as u64;
        reads.blocks += 1;
        self.reads.set(reads);
        // The current reference and file hash were checked above, even on a
        // cache hit. Do not retain decoded blocks across installation.
        if let Some((id, rows)) = self.last_block.borrow().as_ref()
            && *id == link.hash
        {
            return Ok(rows.clone());
        }
        let rows: Arc<[Archived]> = decode::<Block>(&unseal(&self.cipher, &self.binding, &bytes)?)?
            .expand()?
            .into();
        reads.block_expansions += 1;
        self.reads.set(reads);
        self.last_block.replace(Some((link.hash, rows.clone())));
        Ok(rows)
    }

    fn put<T: Serialize>(&self, out: &mut Append, data: &T) -> Result<Link> {
        let bytes = seal(&self.cipher, &self.binding, data)?;
        ensure!(bytes.len() <= MAX_RECORD, "archive block too large");
        self.file.put(self.root.end, out, &bytes)
    }
}
impl View<'_> {
    #[cfg(feature = "redb-control")]
    fn object<T: DeserializeOwned>(&self, hash: Id) -> Result<T> {
        let stored;
        let bytes = if let Some(index) = &self.archive.inline {
            index
                .get(&hash)
                .context("missing inline object")?
                .as_slice()
        } else {
            stored = control::bytes(&self.live, &self.tx, &hash)?;
            &stored
        };
        ensure!(
            bytes.len() <= MAX_RECORD && blake3::hash(bytes).as_bytes() == &hash,
            "wrong archive object"
        );
        let mut reads = self.archive.reads.get();
        reads.pages += 1;
        reads.bytes += bytes.len() as u64;
        self.archive.reads.set(reads);
        decode(&unseal(&self.archive.cipher, &self.archive.binding, bytes)?)
    }

    fn stage<T: Serialize>(&self, out: &mut Append, value: &T) -> Result<Addr> {
        let bytes = seal(&self.archive.cipher, &self.archive.binding, value)?;
        ensure!(bytes.len() <= MAX_RECORD, "oversize object");
        let hash = *blake3::hash(&bytes).as_bytes();
        #[cfg(not(feature = "redb-control"))]
        let link = {
            let at = out.index_end;
            let size = u32::try_from(bytes.len())?;
            out.index_end = at.checked_add(u64::from(size)).context("index end")?;
            Link { at, size, hash }
        };
        #[cfg(feature = "redb-control")]
        let link = hash;
        out.insert.push((hash, bytes));
        Ok(link)
    }

    fn lower_bound(&self, key: Key) -> Result<Option<(Key, Value)>> {
        let Some(mut page) = self.archive.root.page else {
            return Ok(None);
        };
        for _ in 0..MAX_DEPTH {
            match self.object(page)? {
                Page::Leaf(entries) => {
                    let i = entries.partition_point(|(k, _)| *k < key);
                    return Ok(entries.get(i).cloned());
                }
                Page::Branch(children) => {
                    let i = children.partition_point(|(k, _)| *k < key);
                    let Some((_, child)) = children.get(i) else {
                        return Ok(None);
                    };
                    page = *child;
                }
            }
        }
        bail!("invalid archive depth")
    }

    pub fn delivery(&self, n: u64, loaded: Option<&Record>) -> Result<Delivery> {
        if let Some((Key::Proof(last), value)) = self.lower_bound(Key::Proof(n))? {
            let (signature, range) = match value {
                Value::Proof(sig) if last == n => (sig, None),
                Value::Span(first, proof) if first <= n => {
                    ensure!(
                        proof.bounds.first <= first && last <= proof.bounds.last,
                        "wrong proof bounds"
                    );
                    (proof.signature, Some(proof.bounds))
                }
                _ => return Ok(Delivery::Waiting(self.waiting(n)?)),
            };
            let cold;
            let row = if let Some(row) = loaded {
                ensure!(row.original.row.number == n, "wrong receipt row");
                row
            } else {
                cold = self.record(true, n)?;
                &cold
            };
            ensure!(signature.len() == 64, "invalid receipt signature size");
            return Ok(Delivery::Done(Receipt {
                number: n,
                event: row.event,
                envelope: row.wire,
                signature,
                range,
            }));
        }
        Ok(Delivery::Waiting(self.waiting(n)?))
    }

    fn locate(&self, sent: bool, n: u64) -> Result<(Key, Link, Arc<[Archived]>)> {
        let key = if sent { Key::Sent } else { Key::Received };
        let Some((bound, Value::Block(link))) = self.lower_bound(key(n))? else {
            bail!("missing history block")
        };
        let rows = self.archive.load_block(link)?;
        let last = rows.last().context("empty block")?.number();
        ensure!(key(last) == bound, "wrong history block");
        Ok((bound, link, rows))
    }

    pub fn block(&self, sent: bool, n: u64) -> Result<Vec<Archived>> {
        Ok(self.locate(sent, n)?.2.to_vec())
    }

    pub fn record(&self, sent: bool, n: u64) -> Result<Record> {
        let (_, _, rows) = self.locate(sent, n)?;
        rows.get(rows.partition_point(|row| row.number() < n))
            .filter(|row| row.number() == n)
            .cloned()
            .context("missing archived original")?
            .record()
    }

    // Distribute a sorted batch over just the changed paths. Unaffected links
    // are reused verbatim. Each touched leaf is rewritten at most once per cut.
    fn rewrite(
        &self,
        page: Option<Addr>,
        edits: &[(Key, Option<Value>)],
        out: &mut Append,
        depth: u8,
    ) -> Result<Children> {
        ensure!(depth < MAX_DEPTH, "archive index depth");
        let node = match page {
            Some(link) => {
                let page = self.object(link)?;
                out.retire.push(link);
                page
            }
            None => Page::Leaf(Vec::new()),
        };
        match node {
            Page::Leaf(old) => {
                let mut leaf: BTreeMap<_, _> = old.into_iter().collect();
                for (key, value) in edits {
                    match value {
                        Some(Value::Block(new))
                            if matches!(leaf.get(key), Some(Value::Block(_)))
                                && out.replace.is_some() =>
                        {
                            let Some(Value::Block(old)) = leaf.insert(*key, Value::Block(*new))
                            else {
                                bail!("missing original block")
                            };
                            ensure!(
                                Some(old.hash) == out.replace.map(|r| r.hash),
                                "wrong replacement"
                            );
                        }
                        Some(Value::Pending(segment)) => {
                            let old = leaf.insert(*key, Value::Pending(segment.clone()));
                            ensure!(
                                matches!(old, None | Some(Value::Pending(_))),
                                "bad outbox reference"
                            );
                        }
                        Some(value) => ensure!(
                            leaf.insert(*key, value.clone()).is_none(),
                            "duplicate archive key"
                        ),
                        None => {
                            let Some(Value::Pending(_)) = leaf.remove(key) else {
                                bail!("missing pending entry");
                            };
                        }
                    }
                }
                let entries: Vec<_> = leaf.into_iter().collect();
                self.split(entries, Page::Leaf, out)
            }
            Page::Branch(children) => {
                let mut next = Vec::new();
                let mut remaining = edits;
                for (i, (max, child)) in children.iter().enumerate() {
                    let count = if i + 1 == children.len() {
                        remaining.len()
                    } else {
                        remaining.partition_point(|(k, _)| k <= max)
                    };
                    if count == 0 {
                        next.push((*max, *child));
                    } else {
                        next.extend(self.rewrite(
                            Some(*child),
                            &remaining[..count],
                            out,
                            depth + 1,
                        )?);
                    }
                    remaining = &remaining[count..];
                }
                ensure!(remaining.is_empty(), "empty branch");
                self.split(next, Page::Branch, out)
            }
        }
    }

    fn split<T: Clone>(
        &self,
        entries: Vec<(Key, T)>,
        make: impl Fn(Vec<(Key, T)>) -> Page,
        out: &mut Append,
    ) -> Result<Children> {
        let mut links = vec![];
        if !entries.is_empty() {
            let width = entries.len().div_ceil(entries.len().div_ceil(ORDER));
            for chunk in entries.chunks(width) {
                let max = chunk.last().context("empty page")?.0;
                let page = make(chunk.to_vec());
                if let Page::Leaf(leaf) = &page {
                    for (key, value) in leaf {
                        if matches!(key, Key::Proof(_)) {
                            out.proof_leaf_bytes +=
                                postcard::to_slice(&(key, value), &mut [0u8; 256])?.len() as u64;
                        }
                    }
                }
                links.push((max, self.stage(out, &page)?));
                out.tree_bytes += out.insert.last().context("missing index page")?.1.len() as u64;
            }
        }
        Ok(links)
    }

    fn pack<'a>(
        &self,
        sent: bool,
        rows: impl Iterator<Item = &'a Record>,
        delete: &mut Option<Deletion>,
        edits: &mut Edits,
        out: &mut Append,
    ) -> Result<()> {
        let mut block = Block {
            first: 0,
            previous: None,
            rows: Vec::new(),
        };
        let mut size = 0;
        let mut flush = |block: &mut Block| -> Result<()> {
            let n = block
                .first
                .checked_add(block.rows.len() as u64 - 1)
                .context("archive boundary")?;
            let key = if sent { Key::Sent(n) } else { Key::Received(n) };
            edits.insert(key, Some(Value::Block(self.archive.put(out, block)?)));
            block.rows.clear();
            Ok(())
        };
        for row in rows {
            let number = row.original.row.number;
            let deleted = delete
                .as_ref()
                .is_some_and(|target| target.sent == sent && target.number == number);
            if deleted {
                ensure!(
                    delete.take().context("missing hot target")?.event == row.event,
                    "wrong hot target"
                );
            }
            let item = StoredRow::new(row, deleted);
            let bytes = postcard::to_allocvec(&item)?.len();
            let prefix = postcard::to_slice(&(block.rows.len() + 1), &mut [0; 10])?.len();
            if !block.rows.is_empty() && FRAME_OVERHEAD + prefix + size + bytes > BLOCK {
                flush(&mut block)?;
            }
            if block.rows.is_empty() {
                block.first = number;
                block.previous = row.original.row.previous;
                size = postcard::to_allocvec(&(number, block.previous))?.len();
            }
            ensure!(
                block.first.checked_add(block.rows.len() as u64) == Some(number),
                "history gap"
            );
            size += bytes;
            block.rows.push(item);
        }
        if !block.rows.is_empty() {
            flush(&mut block)?;
        }
        Ok(())
    }

    pub fn prepare(&self, history: &History, mut delete: Option<Deletion>) -> Result<Prepared> {
        let archive = self.archive;
        archive.discard_unused(history)?;
        archive.recover_spool(history.base.sent.number, &Cleanup::default(), true)?;
        let mut out = Append {
            #[cfg(not(feature = "redb-control"))]
            index_end: archive.root.index_end,
            end: archive.root.end,
            last: archive.root.last,
            ..Append::default()
        };
        // An interrupted earlier cut can only leave an unreferenced suffix.
        let mut edits = Edits::new();
        #[cfg(not(feature = "redb-control"))]
        let (sent, received) = archive.adopt(history, &mut edits, &mut out)?;
        #[cfg(feature = "redb-control")]
        let (sent, received) = (0, 0);
        self.pack(
            true,
            history.sent.iter().skip(sent).map(|s| &s.record),
            &mut delete,
            &mut edits,
            &mut out,
        )?;
        self.pack(
            false,
            history.received.iter().skip(received),
            &mut delete,
            &mut edits,
            &mut out,
        )?;
        let requests = self.requests(history, &mut out)?;
        let cleanup = self.deliveries(history, &mut edits, &mut out)?;
        if let Some(Deletion {
            sent,
            number,
            event,
        }) = delete
        {
            let (key, old, rows) = self.locate(sent, number)?;
            let first = rows.first().context("missing first")?.number();
            let previous = match &rows[0] {
                Archived::Live(record) => record.original.row.previous,
                Archived::Deleted { .. } => None,
            };
            let target = rows
                .iter()
                .find(|r| r.number() == number)
                .context("missing target")?;
            let Archived::Live(item) = target else {
                bail!("already deleted")
            };
            ensure!(item.event == event, "wrong target");
            let rows = rows
                .iter()
                .cloned()
                .map(|r| match r {
                    Archived::Live(item) => {
                        StoredRow::new(&item, item.original.row.number == number)
                    }
                    Archived::Deleted {
                        request,
                        event,
                        wire,
                        ..
                    } => StoredRow::Deleted {
                        request,
                        event,
                        wire,
                    },
                })
                .collect();
            out.replace = Some(old);
            edits.insert(
                key,
                Some(Value::Block(archive.put(
                    &mut out,
                    &Block {
                        first,
                        previous,
                        rows,
                    },
                )?)),
            );
        }
        ensure!(!edits.is_empty(), "empty cut");
        let mut proof_entries = 0;
        let mut proof_bytes = 0;
        for (key, value) in &edits {
            if let (Key::Proof(_), Some(v)) = (key, value) {
                proof_entries += 1;
                // Same key and value as in Page::Leaf, excluding page framing.
                proof_bytes += postcard::to_slice(&(key, v), &mut [0u8; 256])?.len() as u64;
            }
        }
        let sorted: Vec<_> = edits.into_iter().collect();
        let mut children = self.rewrite(archive.root.page, &sorted, &mut out, 0)?;
        while children.len() > 1 {
            children = self.split(children, Page::Branch, &mut out)?;
        }
        let page = children.pop().context("missing root")?.1;
        Ok(Prepared {
            cleanup,
            inline: archive.inline.clone(),
            root: Root {
                #[cfg(not(feature = "redb-control"))]
                index_end: out.index_end,
                #[cfg(not(feature = "redb-control"))]
                slot: archive.root.slot,
                page: Some(page),
                requests,
                first_new: archive.root.end,
                end: out.end,
                last: out.last,
                retired: out.replace,
            },
            insert: out.insert,
            retire: out.retire,
            stats: Collection {
                history_appended: out.written,
                proof_entries,
                proof_bytes,
                request_runs: out.run_bytes,
                tree_bytes: out.tree_bytes,
                proof_leaf_bytes: out.proof_leaf_bytes,
                root_merges: out.root_merges,
                run_merges: out.merges,
                envelopes_retired: out.acked,
                outbox_written: out.spooled,
                outbox_reclaimed: out.reclaimed,
                history_retired: out.replace.map_or(0, |r| u64::from(r.size)),
                ..Collection::default()
            },
        })
    }
}
