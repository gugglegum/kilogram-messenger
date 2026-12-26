//! Immutable, encrypted blocks and path-copied ordered pages. The authenticated
//! root and committed byte boundary live together in the hot transaction.
//! No archive scan, per-generation directory or unbounded in-memory manifest.
use std::{cell::Cell, collections::BTreeMap, fs::File, path::Path, sync::Arc};

mod blocks;
use anyhow::{Context, Result, bail, ensure};
use blocks::Sidecar;
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
use redb::{ReadTransaction, TableDefinition, WriteTransaction};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use crate::store::{Access, FRAME_OVERHEAD, seal, unseal};
use crate::{Delivery, Envelope, History, Id, Incoming, Receipt, Record, Request, decode};

// Sealed index pages and outstanding envelopes have short lifetimes.
// Their keys are the hashes embedded in the authenticated parent.
const OBJECTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("kilogram2.objects.1");

// Very small indices fit beside the checkpoint. Promotion is one-way,
// bounded and atomic. Once paged, only touched paths are rewritten.
const INLINE_BUDGET: usize = 6 * 1024;
pub(crate) type Inline = Option<BTreeMap<Id, Vec<u8>>>;

const ORDER: usize = 64;
const BLOCK: usize = 32 * 1024;
const MAX_RECORD: usize = 128 * 1024;
const MAX_DEPTH: u8 = 32;

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Link {
    at: u64,
    size: u32,
    hash: Id,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Root {
    page: Option<Id>,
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
    Request(Request),
    Pending(u64),
    Proof(u64),
}

#[derive(Clone, Serialize, Deserialize)]
enum Value {
    Block(Link),
    Pending(Id),
    Number(u64),
    // Number is the index key. Event and envelope IDs are already in the
    // immutable row, including its local deletion marker.
    Proof(Vec<u8>),
}

#[derive(Serialize, Deserialize)]
enum Page {
    Branch(Vec<(Key, Id)>),
    Leaf(Vec<(Key, Value)>),
}

#[derive(Default, Clone, Copy, Serialize)]
pub struct Reads {
    pub pages: u64,
    pub blocks: u64,
    pub envelopes: u64,
    pub bytes: u64,
}

#[derive(Clone)]
pub(crate) struct Archive {
    file: Arc<Sidecar>,
    pub inline: Inline,
    cipher: XChaCha20Poly1305,
    binding: Id,
    root: Root,
    reads: Cell<Reads>,
}

pub(crate) struct View<'a> {
    archive: &'a Archive,
    tx: ReadTransaction,
}

#[derive(Default, Debug, Clone, Copy, Serialize)]
pub struct Collection {
    pub history_appended: u64,
    pub history_retired: u64,
    pub metadata_inserted: u64,
    pub inline_bytes: u64,
    pub pages_retired: u64,
    pub envelopes_retired: u64,
    pub bytes_retired: u64,
}

pub(crate) struct Prepared {
    pub root: Root,
    pub inline: Inline,
    insert: Vec<(Id, Vec<u8>)>,
    retire: Vec<(Id, bool)>,
    pub stats: Collection,
}

impl Prepared {
    pub fn apply(&mut self, tx: &WriteTransaction) -> Result<()> {
        let mut paged = if self.inline.is_none() {
            Some(tx.open_table(OBJECTS)?)
        } else {
            None
        };
        for (hash, envelope) in &self.retire {
            let removed = match &mut self.inline {
                Some(index) => index.remove(hash).context("missing inline object")?,
                None => paged
                    .as_mut()
                    .context("missing object store")?
                    .remove(hash.as_slice())?
                    .context("missing retired object")?
                    .value()
                    .to_vec(),
            };
            ensure!(
                blake3::hash(&removed).as_bytes() == hash,
                "corrupt retired object"
            );
            self.stats.bytes_retired += removed.len() as u64;
            if *envelope {
                self.stats.envelopes_retired += 1;
            } else {
                self.stats.pages_retired += 1;
            }
        }
        self.stats.metadata_inserted = self.insert.iter().map(|(_, b)| b.len() as u64).sum();
        if let Some(index) = &mut self.inline {
            let size = index.values().map(|b| b.len() + 36).sum::<usize>()
                + self.insert.iter().map(|(_, b)| b.len() + 36).sum::<usize>();
            if size <= INLINE_BUDGET {
                for (id, bytes) in self.insert.drain(..) {
                    ensure!(index.insert(id, bytes).is_none(), "duplicate inline object");
                }
                self.stats.inline_bytes = size as u64;
                return Ok(());
            }
            self.insert
                .extend(self.inline.take().context("missing inline metadata")?);
            paged = Some(tx.open_table(OBJECTS)?);
        }
        let mut objects = paged.context("missing object store")?;
        for (hash, bytes) in &self.insert {
            ensure!(
                objects.insert(hash.as_slice(), bytes.as_slice())?.is_none(),
                "duplicate object"
            );
        }
        Ok(())
    }
}

struct Append {
    end: u64,
    replace: Option<Link>,
    written: u64,
    last: Option<Link>,
    insert: Vec<(Id, Vec<u8>)>,
    retire: Vec<(Id, bool)>,
}

pub(crate) struct Deletion {
    pub sent: bool,
    pub number: u64,
    pub event: Id,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Archived {
    Live(Incoming),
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
            Self::Live(i) => Record::new(i.original, i.wire),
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

type Edits = BTreeMap<Key, Option<Value>>;
type Children = Vec<(Key, Id)>;

impl Archive {
    pub fn open(path: &Path, access: Access, key: &Id, binding: Id, root: Root) -> Result<Self> {
        let file = Sidecar::open(path, access, root)?;
        ensure!(
            root.page.is_some() == (root.end != 0),
            "invalid archive boundary"
        );
        let key = Zeroizing::new(blake3::derive_key("kilogram.direct.archive.1", key));
        Ok(Self {
            file: Arc::new(file),
            inline: None,
            cipher: XChaCha20Poly1305::new((&*key).into()),
            binding,
            root,
            reads: Cell::new(Reads::default()),
        })
    }

    pub fn counts(&self) -> Arc<crate::store_io::Counts> {
        self.file.counts.clone()
    }
    pub fn reads(&self) -> Reads {
        self.reads.get()
    }
    pub fn install(&mut self, root: Root) -> Result<()> {
        self.file.publish(root)?;
        self.root = root;
        Ok(())
    }

    pub fn view(&self, tx: ReadTransaction) -> View<'_> {
        View { archive: self, tx }
    }

    fn load_block(&self, link: Link) -> Result<Vec<Archived>> {
        ensure!(link.at < self.root.end, "invalid archive link");
        let bytes = self.file.read(link)?;
        let len = bytes.len();
        let mut reads = self.reads.get();
        reads.bytes += len as u64;
        reads.blocks += 1;
        self.reads.set(reads);
        decode(&unseal(&self.cipher, &self.binding, &bytes)?)
    }

    fn put<T: Serialize>(&self, out: &mut Append, data: &T) -> Result<Link> {
        let bytes = seal(&self.cipher, &self.binding, data)?;
        ensure!(bytes.len() <= MAX_RECORD, "archive block too large");
        self.file.put(self.root.end, out, &bytes)
    }
}
impl View<'_> {
    fn object<T: DeserializeOwned>(&self, hash: Id, page: bool) -> Result<T> {
        let table;
        let guard;
        let bytes = if let Some(index) = &self.archive.inline {
            index
                .get(&hash)
                .context("missing inline object")?
                .as_slice()
        } else {
            table = self.tx.open_table(OBJECTS)?;
            guard = table
                .get(hash.as_slice())?
                .context("missing archive object")?;
            guard.value()
        };
        ensure!(
            bytes.len() <= MAX_RECORD && blake3::hash(bytes).as_bytes() == &hash,
            "wrong archive object"
        );
        let mut reads = self.archive.reads.get();
        if page {
            reads.pages += 1;
        } else {
            reads.envelopes += 1;
        }
        reads.bytes += bytes.len() as u64;
        self.archive.reads.set(reads);
        decode(&unseal(&self.archive.cipher, &self.archive.binding, bytes)?)
    }

    fn stage<T: Serialize>(&self, out: &mut Append, value: &T) -> Result<Id> {
        let bytes = seal(&self.archive.cipher, &self.archive.binding, value)?;
        ensure!(bytes.len() <= MAX_RECORD, "oversize object");
        let hash = *blake3::hash(&bytes).as_bytes();
        out.insert.push((hash, bytes));
        Ok(hash)
    }

    fn lower_bound(&self, key: Key) -> Result<Option<(Key, Value)>> {
        let Some(mut page) = self.archive.root.page else {
            return Ok(None);
        };
        for _ in 0..MAX_DEPTH {
            match self.object(page, true)? {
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

    pub fn request(&self, id: Request) -> Result<Option<u64>> {
        match self.lower_bound(Key::Request(id))? {
            Some((Key::Request(r), Value::Number(n))) if id == r => Ok(Some(n)),
            Some((k, _)) if k == Key::Request(id) => bail!("invalid request reference"),
            _ => Ok(None),
        }
    }

    pub fn next_pending(&self, first: u64) -> Result<Option<u64>> {
        Ok(match self.lower_bound(Key::Pending(first))? {
            Some((Key::Pending(n), Value::Pending(_))) => Some(n),
            Some((Key::Pending(_), _)) => bail!("invalid pending reference"),
            _ => None,
        })
    }

    pub fn delivery(&self, n: u64, loaded: Option<&Record>) -> Result<Delivery> {
        if let Some((Key::Proof(number), Value::Proof(signature))) =
            self.lower_bound(Key::Proof(n))?
            && number == n
        {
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
                number,
                event: row.event,
                envelope: row.wire,
                signature,
            }));
        }
        let Some((Key::Pending(number), Value::Pending(link))) =
            self.lower_bound(Key::Pending(n))?
        else {
            bail!("missing delivery state");
        };
        let envelope: Envelope = self.object(link, false)?;
        ensure!(
            number == n && envelope.number == n,
            "wrong pending envelope"
        );
        Ok(Delivery::Waiting(envelope))
    }

    fn locate(&self, sent: bool, n: u64) -> Result<(Key, Link, Vec<Archived>)> {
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
        Ok(self.locate(sent, n)?.2)
    }

    pub fn record(&self, sent: bool, n: u64) -> Result<Record> {
        self.block(sent, n)?
            .into_iter()
            .find(|row| row.number() == n)
            .context("missing archived original")?
            .record()
    }

    // Distribute a sorted batch over just the changed paths. Unaffected links
    // are reused verbatim. Each touched leaf is rewritten at most once per cut.
    fn rewrite(
        &self,
        page: Option<Id>,
        edits: &[(Key, Option<Value>)],
        out: &mut Append,
        depth: u8,
    ) -> Result<Children> {
        ensure!(depth < MAX_DEPTH, "archive index depth");
        let node = match page {
            Some(link) => {
                let page = self.object(link, true)?;
                out.retire.push((link, false));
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
                        Some(value) => ensure!(
                            leaf.insert(*key, value.clone()).is_none(),
                            "duplicate archive key"
                        ),
                        None => {
                            let Some(Value::Pending(hash)) = leaf.remove(key) else {
                                bail!("missing pending entry");
                            };
                            out.retire.push((hash, true));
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
                links.push((max, self.stage(out, &make(chunk.to_vec()))?));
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
        let mut block: Vec<Archived> = Vec::new();
        let mut size = 0;
        let mut flush = |block: &mut Vec<Archived>| -> Result<()> {
            let n = block.last().context("empty block")?.number();
            let key = if sent { Key::Sent(n) } else { Key::Received(n) };
            edits.insert(key, Some(Value::Block(self.archive.put(out, block)?)));
            block.clear();
            Ok(())
        };
        for row in rows {
            let item = if delete.as_ref().is_some_and(|target| {
                target.sent == sent && target.number == row.original.row.number
            }) {
                let target = delete.take().context("missing hot target")?;
                ensure!(target.event == row.event, "wrong hot target");
                Archived::Deleted {
                    number: target.number,
                    request: row.original.row.request,
                    event: row.event,
                    wire: row.wire,
                }
            } else {
                Archived::Live(Incoming {
                    original: row.original.clone(),
                    wire: row.wire,
                })
            };
            let bytes = postcard::to_allocvec(&item)?.len();
            // Budget the final file, including postcard's variable-width
            // sequence length. A single oversized row keeps its own block.
            let prefix = postcard::to_slice(&(block.len() + 1), &mut [0; 10])?.len();
            if !block.is_empty() && FRAME_OVERHEAD + prefix + size + bytes > BLOCK {
                flush(&mut block)?;
                size = 0;
            }
            block.push(item);
            size += bytes;
        }
        if !block.is_empty() {
            flush(&mut block)?;
        }
        Ok(())
    }

    pub fn prepare(&self, history: &History, mut delete: Option<Deletion>) -> Result<Prepared> {
        let archive = self.archive;
        archive.file.rollback(archive.root.end)?;
        let mut out = Append {
            end: archive.root.end,
            last: archive.root.last,
            replace: None,
            written: 0,
            insert: vec![],
            retire: vec![],
        };
        // An interrupted earlier cut can only leave an unreferenced suffix.
        let mut edits = Edits::new();
        self.pack(
            true,
            history.sent.iter().map(|s| &s.record),
            &mut delete,
            &mut edits,
            &mut out,
        )?;
        self.pack(
            false,
            history.received.iter(),
            &mut delete,
            &mut edits,
            &mut out,
        )?;
        for sent in &history.sent {
            let row = &sent.record.original.row;
            let n = row.number;
            edits.insert(Key::Request(row.request), Some(Value::Number(n)));
            let (key, value) = match &sent.delivery {
                Delivery::Done(ack) => (Key::Proof(n), Value::Proof(ack.signature.clone())),
                Delivery::Waiting(wire) => {
                    (Key::Pending(n), Value::Pending(self.stage(&mut out, wire)?))
                }
            };
            edits.insert(key, Some(value));
        }
        for (&n, proof) in &history.late {
            edits.insert(Key::Pending(n), None);
            edits.insert(Key::Proof(n), Some(Value::Proof(proof.signature.clone())));
        }
        if let Some(Deletion {
            sent,
            number,
            event,
        }) = delete
        {
            let (key, old, mut rows) = self.locate(sent, number)?;
            let target = rows
                .iter_mut()
                .find(|r| r.number() == number)
                .context("missing target")?;
            let Archived::Live(item) = target else {
                bail!("already deleted")
            };
            ensure!(crate::digest(&item.original)? == event, "wrong target");
            *target = Archived::Deleted {
                number,
                request: item.original.row.request,
                event,
                wire: item.wire,
            };
            out.replace = Some(old);
            edits.insert(key, Some(Value::Block(archive.put(&mut out, &rows)?)));
        }
        ensure!(!edits.is_empty(), "empty cut");
        let sorted: Vec<_> = edits.into_iter().collect();
        let mut children = self.rewrite(archive.root.page, &sorted, &mut out, 0)?;
        while children.len() > 1 {
            children = self.split(children, Page::Branch, &mut out)?;
        }
        let page = children.pop().context("missing root")?.1;
        Ok(Prepared {
            inline: archive.inline.clone(),
            root: Root {
                page: Some(page),
                first_new: archive.root.end,
                end: out.end,
                last: out.last,
                retired: out.replace,
            },
            insert: out.insert,
            retire: out.retire,
            stats: Collection {
                history_appended: out.written,
                history_retired: out.replace.map_or(0, |r| u64::from(r.size)),
                ..Collection::default()
            },
        })
    }
}
