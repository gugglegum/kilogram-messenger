//! Per-dialog, append-only index. Only the authenticated checkpoint names
//! reachable pages. A retired page never needs a tombstone or a second write.
use super::*;
use crate::experimental::store_io::Counts;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Mutex;

pub(super) struct Index([Mutex<File>; 2]);

impl Index {
    pub(super) fn open(path: &Path, access: Access, root: Root) -> Result<Self> {
        ensure!(
            root.slot < 2 && root.page.is_some() == (root.index_end != 0),
            "bad index selector"
        );
        let file = |suffix: &str| -> Result<_> {
            let path = path.with_added_extension(suffix);
            if access != Access::Create {
                ensure!(path.symlink_metadata()?.is_file(), "bad index file");
            }
            Ok(Mutex::new(
                File::options()
                    .read(true)
                    .write(access != Access::Browse)
                    .create_new(access == Access::Create)
                    .open(path)?,
            ))
        };
        let idx = Self([file("kgi0")?, file("kgi1")?]);
        let len = idx.file(root.slot)?.metadata()?.len();
        ensure!(len >= root.index_end, "missing index bytes");
        Ok(idx)
    }
    fn file(&self, slot: u8) -> Result<std::sync::MutexGuard<'_, File>> {
        self.0[usize::from(slot)]
            .lock()
            .map_err(|_| anyhow::anyhow!("index lock"))
    }
    fn limit(&self, slot: u8, end: u64, counts: &Counts) -> Result<()> {
        let file = self.file(slot)?;
        let size = file.metadata()?.len();
        ensure!(size >= end, "lost index prefix");
        if size != end {
            file.set_len(end)?;
            counts.resize();
        }
        Ok(())
    }
    fn read(&self, root: Root, link: Link) -> Result<Vec<u8>> {
        let n = link.size as usize;
        ensure!(
            (FRAME_OVERHEAD..=MAX_RECORD).contains(&n)
                && link
                    .at
                    .checked_add(n as u64)
                    .is_some_and(|end| end <= root.index_end),
            "uncommitted index link"
        );
        let mut f = self.file(root.slot)?;
        f.seek(SeekFrom::Start(link.at))?;
        let mut data = vec![0; n];
        f.read_exact(&mut data)?;
        ensure!(
            blake3::hash(&data).as_bytes() == &link.hash,
            "changed index page"
        );
        Ok(data)
    }
    fn append(&self, slot: u8, at: u64, data: &[u8], counts: &Counts) -> Result<()> {
        let mut f = self.file(slot)?;
        ensure!(f.seek(SeekFrom::End(0))? == at, "index length changed");
        f.write_all(data)?;
        counts.write(data.len());
        Ok(())
    }
}

impl Root {
    pub fn relocated_from(&self, a: &Archive) -> bool {
        self.slot != a.root.slot
    }
}
impl Archive {
    pub fn view(&self) -> View<'_> {
        View { archive: self }
    }
    pub fn index_len(&self) -> u64 {
        self.root.index_end
    }
    pub fn trim(&self, counts: &Counts) -> Result<()> {
        self.index
            .limit(self.root.slot, self.root.index_end, counts)?;
        self.index.limit(self.root.slot ^ 1, 0, counts)
    }
}

impl View<'_> {
    pub(super) fn object<T: DeserializeOwned>(&self, link: Link) -> Result<T> {
        let a = self.archive;
        let data = a.index.read(a.root, link)?;
        let mut r = a.reads.get();
        r.pages += 1;
        r.bytes += data.len() as u64;
        a.reads.set(r);
        decode(&unseal(&a.cipher, &a.binding, &data)?)
    }

    /// Relocation only at an explicit quiet point. Bound working memory by
    /// tree depth and a small output buffer, never copy a history block.
    fn relocate(
        &self,
        old: Link,
        tree: Tree,
        depth: u8,
        output: &mut Relocation<'_>,
    ) -> Result<Link> {
        ensure!(depth <= 65, "index depth");
        let child = depth + 1;

        let data = match tree {
            Tree::Pages => {
                let mut page: Page = self.object(old)?;
                if let Page::Branch(ref mut children) = page {
                    for (_, link) in children {
                        *link = self.relocate(*link, tree, child, output)?;
                    }
                }
                seal(&self.archive.cipher, &self.archive.binding, &page)?
            }
            Tree::Requests => {
                let mut dir: requests::Directory = self.object(old)?;
                for link in &mut dir.segments {
                    *link = self.relocate(*link, Tree::Run, child, output)?;
                }
                for link in dir.children.iter_mut().flatten() {
                    *link = self.relocate(*link, tree, child, output)?;
                }
                seal(&self.archive.cipher, &self.archive.binding, &dir)?
            }
            Tree::Run => self.archive.index.read(self.archive.root, old)?,
        };
        ensure!(data.len() <= MAX_RECORD, "page relocation");
        let link = Link {
            at: output.end,
            size: u32::try_from(data.len())?,
            hash: *blake3::hash(&data).as_bytes(),
        };
        output.end = output
            .end
            .checked_add(data.len() as u64)
            .context("index capacity")?;
        output.buf.extend(data);
        if output.buf.len() >= 256 * 1024 {
            output.flush()?;
        }
        Ok(link)
    }

    pub fn repack(&self, counts: &Counts) -> Result<Prepared> {
        let a = self.archive;
        let mut root = a.root;
        root.slot ^= 1;
        a.index.limit(root.slot, 0, counts)?;
        let mut output = Relocation {
            index: &a.index,
            slot: root.slot,
            end: 0,
            buf: vec![],
            counts,
        };
        root.page = root
            .page
            .map(|l| self.relocate(l, Tree::Pages, 0, &mut output))
            .transpose()?;
        root.requests = root
            .requests
            .map(|l| self.relocate(l, Tree::Requests, 0, &mut output))
            .transpose()?;
        output.flush()?;
        root.index_end = output.end;
        root.first_new = root.end;
        root.retired = None;
        Ok(Prepared {
            root,
            cleanup: Cleanup::default(),
            inline: None,
            insert: vec![],
            retire: vec![],
            stats: Collection::default(),
        })
    }
}

#[derive(Clone, Copy)]
enum Tree {
    Pages,
    Requests,
    Run,
}
struct Relocation<'a> {
    index: &'a Index,
    slot: u8,
    end: u64,
    buf: Vec<u8>,
    counts: &'a Counts,
}
impl Relocation<'_> {
    fn flush(&mut self) -> Result<()> {
        if !self.buf.is_empty() {
            self.index.append(
                self.slot,
                self.end - self.buf.len() as u64,
                &self.buf,
                self.counts,
            )?;
            self.buf.clear();
        }
        Ok(())
    }
}

impl Prepared {
    pub fn persist(&mut self, a: &Archive, counts: &Counts) -> Result<()> {
        let slot = self.root.slot;
        if slot == a.root.slot {
            for link in &self.retire {
                self.stats.bytes_retired += u64::from(link.size);
                self.stats.pages_retired += 1;
            }
            let bytes: Vec<u8> = self.insert.drain(..).flat_map(|(_, page)| page).collect();
            ensure!(
                a.root.index_end.checked_add(bytes.len() as u64) == Some(self.root.index_end),
                "index boundary"
            );
            self.stats.metadata_inserted = bytes.len() as u64;
            self.stats.paged_values = bytes.len() as u64;
            a.index.append(slot, a.root.index_end, &bytes, counts)?;
        }
        let f = a.index.file(slot)?;
        ensure!(
            f.metadata()?.len() == self.root.index_end,
            "incomplete index"
        );
        f.sync_all()?;
        counts.sync();
        Ok(())
    }
}

#[cfg(test)]
impl View<'_> {
    pub(crate) fn native_hashes(&self) -> Result<std::collections::BTreeSet<Vec<u8>>> {
        let mut keys = std::collections::BTreeSet::new();
        let root = self.archive.root;
        let mut stack = vec![];
        if let Some(link) = root.page {
            stack.push((link, Tree::Pages));
        }
        if let Some(link) = root.requests {
            stack.push((link, Tree::Requests));
        }
        while let Some((link, tree)) = stack.pop() {
            ensure!(keys.insert(link.hash.to_vec()), "duplicate live link");
            match tree {
                Tree::Pages => {
                    if let Page::Branch(branch) = self.object(link)? {
                        stack.extend(branch.into_iter().map(|(_, l)| (l, tree)));
                    }
                }
                Tree::Requests => {
                    let dir: requests::Directory = self.object(link)?;
                    stack.extend(dir.children.into_iter().flatten().map(|l| (l, tree)));
                    stack.extend(dir.segments.into_iter().map(|l| (l, Tree::Run)));
                }
                Tree::Run => {
                    let _: Vec<(Request, u64)> = self.object(link)?;
                }
            }
        }
        Ok(keys)
    }
}
