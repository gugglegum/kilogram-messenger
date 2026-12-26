//! Immutable, encrypted blocks and path-copied ordered pages. The authenticated
//! root and committed byte boundary live together in the hot transaction.
//! No archive scan, per-generation directory or unbounded in-memory manifest.
use std::{
    cell::Cell,
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, bail, ensure};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
use redb::{ReadTransaction, TableDefinition, WriteTransaction};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use crate::store::{Access, seal, unseal};
use crate::{Delivery, Envelope, History, Id, Incoming, Receipt, Record, Request, decode};

// Sealed index pages and outstanding envelopes have short lifetimes.
// Their keys are the hashes embedded in the authenticated parent.
const OBJECTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("kilogram2.objects.1");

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
    pub end: u64,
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
    Proof(Receipt),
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
    cipher: XChaCha20Poly1305,
    binding: Id,
    root: Root,
    reads: Cell<Reads>,
}

struct Sidecar {
    file: File,
    cursor: Mutex<()>,
}

impl Sidecar {
    // Limit cursor sharing to individual reads or buffered appends. In
    // particular, syncing the worker's writes never holds the cursor.
    fn at<T>(&self, offset: u64, op: impl FnOnce(&mut &File) -> std::io::Result<T>) -> Result<T> {
        let _guard = self
            .cursor
            .lock()
            .map_err(|_| anyhow::anyhow!("archive cursor poisoned"))?;
        let mut f = &self.file;
        f.seek(SeekFrom::Start(offset))?;
        Ok(op(&mut f)?)
    }
}

pub(crate) struct View<'a> {
    archive: &'a Archive,
    tx: ReadTransaction,
}

#[derive(Default, Debug, Clone, Copy, Serialize)]
pub struct Collection {
    pub history_appended: u64,
    pub metadata_inserted: u64,
    pub pages_retired: u64,
    pub envelopes_retired: u64,
    pub bytes_retired: u64,
}

pub(crate) struct Prepared {
    pub root: Root,
    insert: Vec<(Id, Vec<u8>)>,
    retire: Vec<(Id, bool)>,
    pub stats: Collection,
}

impl Prepared {
    pub fn apply(&mut self, tx: &WriteTransaction) -> Result<()> {
        let mut objects = tx.open_table(OBJECTS)?;
        for (hash, envelope) in &self.retire {
            let removed = objects
                .remove(hash.as_slice())?
                .context("missing retired object")?;
            ensure!(
                blake3::hash(removed.value()).as_bytes() == hash,
                "corrupt retired object"
            );
            self.stats.bytes_retired += removed.value().len() as u64;
            if *envelope {
                self.stats.envelopes_retired += 1;
            } else {
                self.stats.pages_retired += 1;
            }
        }
        for (hash, bytes) in &self.insert {
            ensure!(
                objects.insert(hash.as_slice(), bytes.as_slice())?.is_none(),
                "duplicate object"
            );
            self.stats.metadata_inserted += bytes.len() as u64;
        }
        Ok(())
    }
}

struct Append {
    end: u64,
    buffer: Vec<u8>,
    insert: Vec<(Id, Vec<u8>)>,
    retire: Vec<(Id, bool)>,
}

impl Append {
    fn drain(&mut self, file: &Sidecar) -> Result<()> {
        if !self.buffer.is_empty() {
            file.at(self.end - self.buffer.len() as u64, |f| {
                f.write_all(&self.buffer)
            })?;
            self.buffer.clear();
        }
        Ok(())
    }
}

type Edits = BTreeMap<Key, Option<Value>>;
type Children = Vec<(Key, Id)>;

impl Archive {
    pub fn open(path: &Path, access: Access, key: &Id, binding: Id, root: Root) -> Result<Self> {
        let mut name = path.as_os_str().to_owned();
        name.push(".kga");
        let file = OpenOptions::new()
            .read(true)
            .write(access != Access::Browse)
            .create_new(access == Access::Create)
            .open(name)?;
        if access == Access::Browse {
            file.try_lock_shared()
        } else {
            file.try_lock()
        }
        .context("archive already open")?;
        ensure!(file.metadata()?.len() >= root.end, "missing archive suffix");
        ensure!(
            root.page.is_some() == (root.end != 0),
            "invalid archive boundary"
        );
        let key = Zeroizing::new(blake3::derive_key("kilogram.direct.archive.1", key));
        Ok(Self {
            file: Arc::new(Sidecar {
                file,
                cursor: Mutex::new(()),
            }),
            cipher: XChaCha20Poly1305::new((&*key).into()),
            binding,
            root,
            reads: Cell::new(Reads::default()),
        })
    }

    pub fn reads(&self) -> Reads {
        self.reads.get()
    }
    pub fn install(&mut self, root: Root) {
        self.root = root;
    }

    pub fn view(&self, tx: ReadTransaction) -> View<'_> {
        View { archive: self, tx }
    }

    fn load_block(&self, link: Link) -> Result<Vec<Incoming>> {
        let len = link.size as usize;
        ensure!(
            (44..=MAX_RECORD).contains(&len)
                && link
                    .at
                    .checked_add(len as u64)
                    .is_some_and(|end| end <= self.root.end),
            "invalid archive link"
        );
        let mut bytes = vec![0; len];
        self.file.at(link.at, |f| f.read_exact(&mut bytes))?;
        let mut reads = self.reads.get();
        reads.bytes += len as u64;
        reads.blocks += 1;
        self.reads.set(reads);
        ensure!(
            blake3::hash(&bytes).as_bytes() == &link.hash,
            "wrong archive block"
        );
        decode(&unseal(&self.cipher, &self.binding, &bytes)?)
    }

    fn put<T: Serialize>(&self, out: &mut Append, data: &T) -> Result<Link> {
        let bytes = seal(&self.cipher, &self.binding, data)?;
        ensure!(bytes.len() <= MAX_RECORD, "archive block too large");
        let at = out.end;
        out.end = at
            .checked_add(bytes.len() as u64)
            .context("archive overflow")?;
        out.buffer.extend_from_slice(&bytes);
        if out.buffer.len() >= MAX_RECORD {
            out.drain(&self.file)?;
        }
        Ok(Link {
            at,
            size: bytes.len() as u32,
            hash: *blake3::hash(&bytes).as_bytes(),
        })
    }
}
impl View<'_> {
    fn object<T: DeserializeOwned>(&self, hash: Id, page: bool) -> Result<T> {
        let table = self.tx.open_table(OBJECTS)?;
        let value = table
            .get(hash.as_slice())?
            .context("missing archive object")?;
        let bytes = value.value();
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

    pub fn delivery(&self, n: u64) -> Result<Delivery> {
        if let Some((Key::Proof(number), Value::Proof(proof))) = self.lower_bound(Key::Proof(n))?
            && number == n
        {
            ensure!(proof.number == n, "wrong proof");
            return Ok(Delivery::Done(proof));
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

    pub fn block(&self, sent: bool, n: u64) -> Result<Vec<Incoming>> {
        let key = if sent { Key::Sent } else { Key::Received };
        let Some((bound, Value::Block(link))) = self.lower_bound(key(n))? else {
            bail!("missing history block");
        };
        let rows: Vec<Incoming> = self.archive.load_block(link)?;
        let last = rows.last().context("empty block")?.original.row.number;
        ensure!(key(last) == bound, "wrong history block");
        Ok(rows)
    }

    pub fn record(&self, sent: bool, n: u64) -> Result<Record> {
        let row = self
            .block(sent, n)?
            .into_iter()
            .find(|row| row.original.row.number == n)
            .context("missing archived original")?;
        Record::new(row.original, row.wire)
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
        edits: &mut Edits,
        out: &mut Append,
    ) -> Result<()> {
        let mut block: Vec<Incoming> = Vec::new();
        let mut size = 0;
        let mut flush = |block: &mut Vec<Incoming>| -> Result<()> {
            let n = block.last().context("empty block")?.original.row.number;
            let key = if sent { Key::Sent(n) } else { Key::Received(n) };
            edits.insert(key, Some(Value::Block(self.archive.put(out, block)?)));
            block.clear();
            Ok(())
        };
        for row in rows {
            let item = Incoming {
                original: row.original.clone(),
                wire: row.wire,
            };
            let bytes = postcard::to_allocvec(&item)?.len();
            if !block.is_empty() && size + bytes > BLOCK {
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

    pub fn prepare(&self, history: &History) -> Result<Prepared> {
        let archive = self.archive;
        ensure!(
            archive.file.file.metadata()?.len() >= archive.root.end,
            "truncated archive"
        );
        let mut out = Append {
            end: archive.root.end,
            buffer: Vec::new(),
            insert: vec![],
            retire: vec![],
        };
        // An interrupted earlier cut can only leave an unreferenced suffix.
        let mut edits = Edits::new();
        self.pack(
            true,
            history.sent.iter().map(|s| &s.record),
            &mut edits,
            &mut out,
        )?;
        self.pack(false, history.received.iter(), &mut edits, &mut out)?;
        for sent in &history.sent {
            let row = &sent.record.original.row;
            let n = row.number;
            edits.insert(Key::Request(row.request), Some(Value::Number(n)));
            let (key, value) = match &sent.delivery {
                Delivery::Done(ack) => (Key::Proof(n), Value::Proof(ack.clone())),
                Delivery::Waiting(wire) => {
                    (Key::Pending(n), Value::Pending(self.stage(&mut out, wire)?))
                }
            };
            edits.insert(key, Some(value));
        }
        for (&n, proof) in &history.late {
            edits.insert(Key::Pending(n), None);
            edits.insert(Key::Proof(n), Some(Value::Proof(proof.clone())));
        }
        ensure!(!edits.is_empty(), "empty cut");
        let sorted: Vec<_> = edits.into_iter().collect();
        let mut children = self.rewrite(archive.root.page, &sorted, &mut out, 0)?;
        while children.len() > 1 {
            children = self.split(children, Page::Branch, &mut out)?;
        }
        let page = children.pop().context("missing root")?.1;
        let file = &archive.file.file;
        out.drain(&archive.file)?;
        let end = out.end;
        let excess = file.metadata()?.len() > end;
        if excess {
            file.set_len(end)?;
        }
        if excess || end > archive.root.end {
            file.sync_all()?;
        }
        Ok(Prepared {
            root: Root {
                page: Some(page),
                end,
            },
            insert: out.insert,
            retire: out.retire,
            stats: Collection {
                history_appended: end - archive.root.end,
                ..Collection::default()
            },
        })
    }
}
