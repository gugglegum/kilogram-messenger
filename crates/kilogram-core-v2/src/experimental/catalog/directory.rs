//! Append small authenticated directories followed by independently sealed
//! values. Recovery reads only descriptors. Body corruption is local to the
//! selected member, even when several members shared one durable commit.
use super::*;
use crate::experimental::store::{Access, FRAME_OVERHEAD as TAG, joint::Joint, native};
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
const FRAME: usize = 512 * 1024;
const MAX_GROUP: usize = 32;
const MAX_EXTENSION: u64 = ((MAX_GROUP + 1) * FRAME) as u64;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) enum Target {
    Card {
        key: Id,
        rank: u64,
    },
    Piece {
        scope: Id,
        generation: u64,
        anchor: Id,
        pos: u16,
    },
}
#[derive(Clone, Copy, Serialize, Deserialize)]
struct Descriptor {
    target: Target,
    size: u32,
    hash: Id,
}
#[derive(Clone, Copy)]
pub(super) struct Location {
    pub(super) at: u64,
    size: u32,
    hash: Id,
}

#[derive(Clone)]
pub(super) struct Source {
    file: Arc<Mutex<File>>,
    counts: Arc<store_io::Counts>,
}
impl Source {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, File>> {
        self.file
            .lock()
            .map_err(|_| anyhow::anyhow!("directory file lock"))
    }
    fn bytes(&self, at: u64, n: usize) -> Result<Vec<u8>> {
        let mut f = self.lock()?;
        f.seek(SeekFrom::Start(at))?;
        let mut data = vec![0; n];
        f.read_exact(&mut data)?;
        self.counts.read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(data)
    }
    pub(super) fn read(&self, loc: Location) -> Result<Vec<u8>> {
        let data = self.bytes(loc.at, loc.size as usize)?;
        ensure!(
            *blake3::hash(&data).as_bytes() == loc.hash,
            "damaged directory value"
        );
        Ok(data)
    }
}
#[derive(Clone)]
pub(crate) struct Shared(Arc<Mutex<Directory>>);

struct Pieces {
    generation: u64,
    anchor: Id,
    items: BTreeMap<u16, Location>,
}
pub(super) struct Directory {
    pub source: Source,
    pub rows: BTreeMap<u64, Location>,
    pub by_key: BTreeMap<Id, u64>,
    groups: BTreeMap<Id, Pieces>,
    path: std::path::PathBuf,
    keys: Keys,
    chain: Id,
    end: u64,
    stale: u64,
    uncertain: bool,
    _lease: Arc<File>,
}

impl Shared {
    pub(super) fn lock(&self) -> Result<std::sync::MutexGuard<'_, Directory>> {
        let d = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("directory lock"))?;
        ensure!(!d.uncertain, "directory requires reopen");
        Ok(d)
    }
    pub(super) fn open(
        path: &Path,
        keys: &Keys,
        counts: Arc<store_io::Counts>,
        access: Access,
    ) -> Result<Self> {
        let create = access == Access::Create;
        let writer = access != Access::Browse;
        let lease = File::options()
            .read(true)
            .write(writer)
            .create_new(create)
            .open(path.with_added_extension("lock"))?;
        if writer {
            lease.try_lock()?;
        } else {
            lease.try_lock_shared()?;
        }
        if create {
            std::fs::create_dir(path.with_added_extension("chats"))?;
        } else {
            ensure!(path.symlink_metadata()?.is_file(), "missing directory");
        }
        let mut d = Directory::empty(path, keys.clone(), Arc::new(lease), counts, create, writer)?;
        if create {
            d.initialize()?;
        } else {
            d.recover(writer)?;
        }
        Ok(Self(Arc::new(Mutex::new(d))))
    }

    pub(crate) fn pieces(
        &self,
        scope: Id,
        generation: u64,
        anchor: Id,
    ) -> Result<(Joint, crate::experimental::store::joint::Pieces)> {
        let mut d = self.lock()?;
        d.retire(scope, generation);
        let mut joint = Joint::default();
        let mut pieces = VecDeque::new();
        if let Some(group) = d.groups.get(&scope) {
            ensure!(
                group.generation < generation
                    || (group.generation == generation && group.anchor == anchor),
                "mismatched group root"
            );
            if group.generation == generation {
                for (&pos, &loc) in &group.items {
                    let data = d.source.read(loc)?;
                    joint.push(pos, &data)?;
                    pieces.push_back((pos, data));
                }
            }
        }
        Ok((joint, pieces))
    }
    pub(crate) fn joint(&self, scope: Id, generation: u64, anchor: Id) -> Result<Joint> {
        Ok(self.pieces(scope, generation, anchor)?.0)
    }
    pub(crate) fn retire(&self, scope: Id, generation: u64) -> Result<()> {
        self.lock()?.retire(scope, generation);
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn piece_at(&self, scope: Id) -> Result<u64> {
        Ok(self.lock()?.groups[&scope]
            .items
            .first_key_value()
            .context("missing group")?
            .1
            .at)
    }
    pub(crate) fn consolidate(&self) -> Result<()> {
        let mut d = self.lock()?;
        if d.stale > 0 {
            d.compact()?;
        }
        Ok(())
    }
}

impl Directory {
    fn empty(
        path: &Path,
        keys: Keys,
        lease: Arc<File>,
        counts: Arc<store_io::Counts>,
        create: bool,
        writer: bool,
    ) -> Result<Self> {
        let file = File::options()
            .read(true)
            .write(writer)
            .create_new(create)
            .open(path)?;
        let chain = digest(&("kilogram.native.directory.1", keys.binding))?;
        Ok(Self {
            path: std::path::absolute(path)?,
            keys,
            source: Source {
                file: Arc::new(Mutex::new(file)),
                counts,
            },
            chain,
            rows: BTreeMap::new(),
            by_key: BTreeMap::new(),
            groups: BTreeMap::new(),
            end: 0,
            stale: 0,
            uncertain: false,
            _lease: lease,
        })
    }
    fn initialize(&self) -> Result<()> {
        let tag = seal(&self.keys.cipher, &self.chain, &())?;
        let mut f = self.source.lock()?;
        f.write_all(&tag)?;
        self.source.counts.write(tag.len());
        f.sync_all()?;
        self.source.counts.sync();
        Ok(())
    }

    pub fn validate_next(&self, scope: Id, generation: u64, anchor: Id, pos: u16) -> Result<()> {
        ensure!(usize::from(pos) < crate::MAX_ITEMS + 2, "group position");
        if let Some(old) = self.groups.get(&scope) {
            ensure!(
                old.generation < generation
                    || (old.generation == generation
                        && old.anchor == anchor
                        && old
                            .items
                            .last_key_value()
                            .is_none_or(|(&prev, _)| prev < pos)),
                "group sequence"
            );
        }
        Ok(())
    }
    fn retire(&mut self, scope: Id, generation: u64) {
        if self
            .groups
            .get(&scope)
            .is_some_and(|p| p.generation < generation)
            && let Some(old) = self.groups.remove(&scope)
        {
            for loc in old.items.values() {
                self.stale += u64::from(loc.size);
            }
        }
    }
    fn apply(&mut self, header: &[u8], items: Vec<Descriptor>) -> Result<()> {
        ensure!(
            (1..=MAX_GROUP).contains(&items.len()),
            "bad directory group"
        );
        let mut at = self
            .end
            .checked_add(header.len() as u64)
            .context("directory end")?;
        for Descriptor { target, size, hash } in items {
            ensure!(
                (TAG + 1..=FRAME).contains(&(size as usize)),
                "directory value size"
            );
            let loc = Location { at, size, hash };
            at = at
                .checked_add(u64::from(size))
                .context("directory offset")?;
            match target {
                Target::Card { key, rank } => {
                    if let Some(old) = self.by_key.insert(key, rank) {
                        self.stale +=
                            u64::from(self.rows.remove(&old).context("missing card")?.size);
                    }
                    ensure!(self.rows.insert(rank, loc).is_none(), "rank collision");
                }
                Target::Piece {
                    scope,
                    generation,
                    anchor,
                    pos,
                } => {
                    self.validate_next(scope, generation, anchor, pos)?;
                    self.retire(scope, generation);
                    self.groups
                        .entry(scope)
                        .or_insert_with(|| Pieces {
                            generation,
                            anchor,
                            items: BTreeMap::new(),
                        })
                        .items
                        .insert(pos, loc);
                }
            }
        }
        self.end = at;
        self.chain = *blake3::hash(header).as_bytes();
        Ok(())
    }
    fn recover(&mut self, writer: bool) -> Result<()> {
        let len = self.source.lock()?.metadata()?.len();
        loop {
            let size = u32::from_le_bytes(
                self.source
                    .bytes(self.end, 4)?
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("length"))?,
            ) as usize;
            ensure!((TAG..=FRAME).contains(&size), "directory header");
            let mut header = (size as u32).to_le_bytes().to_vec();
            header.extend(self.source.bytes(self.end + 4, size - 4)?);
            let payload = unseal(&self.keys.cipher, &self.chain, &header)?;
            if size == TAG {
                let end = self
                    .end
                    .checked_add(TAG as u64)
                    .context("directory length")?;
                ensure!(
                    payload.is_empty() && len >= end && len - end <= MAX_EXTENSION,
                    "directory footer"
                );
                if writer {
                    let f = self.source.lock()?;
                    if len > end {
                        f.set_len(end)?;
                        self.source.counts.resize();
                    }
                    f.sync_all()?;
                    self.source.counts.sync();
                }
                return Ok(());
            }
            self.apply(&header, decode(&payload)?)?;
            ensure!(self.end < len, "missing directory body");
        }
    }

    pub fn append(&mut self, updates: Updates) -> Result<()> {
        if self.stale >= 256 * 1024 && self.stale >= self.end / 3 {
            self.compact()?;
        }
        let items = updates
            .into_iter()
            .map(|(target, data)| {
                let desc = Descriptor {
                    target,
                    size: data.len() as u32,
                    hash: *blake3::hash(&data).as_bytes(),
                };
                (desc, data)
            })
            .collect();
        self.extend(items, true)
    }
    fn extend(&mut self, updates: Vec<(Descriptor, Vec<u8>)>, sync: bool) -> Result<()> {
        ensure!(
            (1..=MAX_GROUP).contains(&updates.len()),
            "invalid batch size"
        );
        let items: Vec<_> = updates.iter().map(|(desc, _)| *desc).collect();
        let header = seal(&self.keys.cipher, &self.chain, &items)?;
        let mut bytes = header[TAG..].to_vec();
        for (_, data) in updates {
            bytes.extend(data);
        }
        let start = self.end;
        self.uncertain = true;
        self.apply(&header, items)?;
        bytes.extend(seal(&self.keys.cipher, &self.chain, &())?);
        {
            let mut f = self.source.lock()?;
            ensure!(
                f.seek(SeekFrom::End(0))? == start + TAG as u64,
                "directory changed"
            );
            f.write_all(&bytes)?;
            self.source.counts.write(bytes.len());
            f.seek(SeekFrom::Start(start))?;
            f.write_all(&header[..TAG])?;
            self.source.counts.write(TAG);
            if sync {
                f.sync_all()?;
                self.source.counts.sync();
            }
        }
        self.uncertain = false;
        Ok(())
    }

    // Only the directory and unabsorbed cross-dialog sends are relocated.
    // No original, history index or ordinary single-dialog tail is copied.
    fn compact(&mut self) -> Result<()> {
        let next = self.path.with_added_extension("chats").join("catalog.next");
        if next.try_exists()? {
            ensure!(
                next.symlink_metadata()?.is_file(),
                "unexpected staging file"
            );
            std::fs::remove_file(&next)?;
        }
        let mut dst = Self::empty(
            &next,
            self.keys.clone(),
            self._lease.clone(),
            self.source.counts.clone(),
            true,
            true,
        )?;
        dst.initialize()?;
        let cards = self
            .by_key
            .iter()
            .map(|(&key, &rank)| (Target::Card { key, rank }, self.rows[&rank]));
        let pieces = self.groups.iter().flat_map(|(&scope, p)| {
            p.items.iter().map(move |(&pos, &loc)| {
                (
                    Target::Piece {
                        scope,
                        generation: p.generation,
                        anchor: p.anchor,
                        pos,
                    },
                    loc,
                )
            })
        });
        let mut batch = vec![];
        for (target, loc) in cards.chain(pieces) {
            // Preserve the original protected digest. A damaged member
            // remains unreadable, without blocking retirement in other chats.
            let data = self.source.bytes(loc.at, loc.size as usize)?;
            batch.push((
                Descriptor {
                    target,
                    size: loc.size,
                    hash: loc.hash,
                },
                data,
            ));
            if batch.len() == MAX_GROUP {
                dst.extend(std::mem::take(&mut batch), false)?;
            }
        }
        if !batch.is_empty() {
            dst.extend(batch, false)?;
        }
        dst.source.lock()?.sync_all()?;
        dst.source.counts.sync();
        self.uncertain = true;
        native::publish(&next, &self.path)?;
        dst.path.clone_from(&self.path);
        *self = dst;
        Ok(())
    }
}
