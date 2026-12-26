//! Immutable, encrypted blocks and path-copied ordered pages. The authenticated
//! root and committed byte boundary live together in the hot transaction.
//! No archive scan, per-generation directory or unbounded in-memory manifest.
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use crate::store::{seal, unseal};
use crate::{Delivery, Envelope, History, Id, Incoming, Receipt, Record, Request, decode};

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
    page: Option<Link>,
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
    Number(u64),
    Proof(Receipt),
}

#[derive(Serialize, Deserialize)]
enum Page {
    Branch(Vec<(Key, Link)>),
    Leaf(Vec<(Key, Value)>),
}

#[derive(Default, Clone, Copy, Serialize)]
pub struct Reads {
    pub pages: u64,
    pub blocks: u64,
    pub bytes: u64,
}

pub(crate) struct Archive {
    file: RefCell<File>,
    cipher: XChaCha20Poly1305,
    binding: Id,
    root: Root,
    reads: Cell<Reads>,
}

// The same file is also read while path-copying. Seek only when draining
// this bounded buffer, never assume that the previous write set the cursor.
struct Append {
    end: u64,
    buffer: Vec<u8>,
}

impl Append {
    fn drain(&mut self, file: &mut File) -> Result<()> {
        if !self.buffer.is_empty() {
            file.seek(SeekFrom::Start(self.end - self.buffer.len() as u64))?;
            file.write_all(&self.buffer)?;
            self.buffer.clear();
        }
        Ok(())
    }
}

type Edits = BTreeMap<Key, Option<Value>>;
type Children = Vec<(Key, Link)>;

impl Archive {
    pub fn open(path: &Path, create: bool, key: &Id, binding: Id, root: Root) -> Result<Self> {
        let mut name = path.as_os_str().to_owned();
        name.push(".kga");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(create)
            .open(name)?;
        file.try_lock().context("archive already open")?;
        ensure!(file.metadata()?.len() >= root.end, "missing archive suffix");
        ensure!(
            root.page.is_some() == (root.end != 0),
            "invalid archive boundary"
        );
        let key = Zeroizing::new(blake3::derive_key("kilogram.direct.archive.1", key));
        Ok(Self {
            file: RefCell::new(file),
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

    fn load<T: DeserializeOwned>(&self, link: Link, page: bool) -> Result<T> {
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
        let mut file = self.file.borrow_mut();
        file.seek(SeekFrom::Start(link.at))?;
        file.read_exact(&mut bytes)?;
        let mut reads = self.reads.get();
        reads.bytes += len as u64;
        if page {
            reads.pages += 1;
        } else {
            reads.blocks += 1;
        }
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
            out.drain(&mut self.file.borrow_mut())?;
        }
        Ok(Link {
            at,
            size: bytes.len() as u32,
            hash: *blake3::hash(&bytes).as_bytes(),
        })
    }

    fn lower_bound(&self, key: Key) -> Result<Option<(Key, Value)>> {
        let Some(mut page) = self.root.page else {
            return Ok(None);
        };
        for _ in 0..MAX_DEPTH {
            match self.load(page, true)? {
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
            Some((Key::Pending(n), Value::Block(_))) => Some(n),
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
        let Some((Key::Pending(number), Value::Block(link))) = self.lower_bound(Key::Pending(n))?
        else {
            bail!("missing delivery state");
        };
        let envelope: Envelope = self.load(link, false)?;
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
        let rows: Vec<Incoming> = self.load(link, false)?;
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
        page: Option<Link>,
        edits: &[(Key, Option<Value>)],
        out: &mut Append,
        depth: u8,
    ) -> Result<Children> {
        ensure!(depth < MAX_DEPTH, "archive index depth");
        let node = match page {
            Some(link) => self.load(link, true)?,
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
                        None => ensure!(leaf.remove(key).is_some(), "missing pending entry"),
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
                links.push((max, self.put(out, &make(chunk.to_vec()))?));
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
            edits.insert(key, Some(Value::Block(self.put(out, block)?)));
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

    pub fn prepare(&self, history: &History) -> Result<Root> {
        ensure!(
            self.file.borrow().metadata()?.len() >= self.root.end,
            "truncated archive"
        );
        let mut out = Append {
            end: self.root.end,
            buffer: Vec::new(),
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
                    (Key::Pending(n), Value::Block(self.put(&mut out, wire)?))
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
        let mut children = self.rewrite(self.root.page, &sorted, &mut out, 0)?;
        while children.len() > 1 {
            children = self.split(children, Page::Branch, &mut out)?;
        }
        let page = children.pop().context("missing root")?.1;
        let mut file = self.file.borrow_mut();
        out.drain(&mut file)?;
        let end = out.end;
        if file.metadata()?.len() > end {
            file.set_len(end)?;
        }
        file.sync_all()?;
        Ok(Root {
            page: Some(page),
            end,
        })
    }
}
