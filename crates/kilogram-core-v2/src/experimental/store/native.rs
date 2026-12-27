//! A sealed checkpoint selects the immutable index prefix, history and
//! journal generation together. The journal lease spans staging and rename.
use super::*;
use std::path::PathBuf;

// The staging name is reserved inside the disposable profile. Never open
// an old staging inode for write, even if a failed publication left one.
pub(crate) fn stage(path: &Path, bytes: &[u8], counts: &store_io::Counts) -> Result<PathBuf> {
    let next = path.with_added_extension("kga").join("root.next");
    match next.symlink_metadata() {
        Ok(info) => {
            ensure!(info.is_file(), "unexpected staging file");
            std::fs::remove_file(&next)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    write_new(&next, bytes, counts)?;
    Ok(next)
}

pub(crate) fn write_new(path: &Path, bytes: &[u8], counts: &store_io::Counts) -> Result<()> {
    let mut f = File::create_new(path)?;
    f.write_all(bytes)?;
    counts.write(bytes.len());
    f.sync_all()?;
    counts.sync();
    Ok(())
}

pub(crate) fn publish(next: &Path, path: &Path) -> Result<()> {
    ensure!(path.symlink_metadata()?.is_file(), "lost current root");
    std::fs::rename(next, path)?;
    #[cfg(unix)]
    File::open(path.parent().context("missing parent")?)?.sync_all()?;
    Ok(())
}

impl Store {
    pub(super) fn create_root(&mut self) -> Result<()> {
        let data = seal(
            &self.cipher,
            &self.snapshot_aad,
            &Option::<Checkpoint>::None,
        )?;
        write_new(&self.path, &data, &self.counts)?;
        self.anchor = *blake3::hash(&data).as_bytes();
        Ok(())
    }

    pub(super) fn read_root(&mut self, history: &mut History) -> Result<Option<Checkpoint>> {
        let meta = self.path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= MAX_FRAME as u64,
            "invalid root"
        );
        let mut data = vec![0; meta.len() as usize];
        File::open(&self.path)?.read_exact(&mut data)?;
        self.counts
            .read
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        let cut: Option<Checkpoint> = decode(&unseal(&self.cipher, &self.snapshot_aad, &data)?)?;
        self.anchor = *blake3::hash(&data).as_bytes();
        let Some(mut cut) = cut else { return Ok(None) };
        ensure!(
            cut.generation > 0
                && cut.stats.commits > 0
                && !cut.session.is_empty()
                && cut.wire_window.len() <= crate::experimental::WIRE_WINDOW
                && cut.inline.is_none(),
            "invalid native checkpoint"
        );
        self.opening.checkpoint_bytes = data.len() as u64;
        self.credit = cut.credit;
        self.chain = cut.chain;
        self.base_chain = cut.chain;
        self.base = cut.stats;
        self.stats = cut.stats;
        self.generation = cut.generation;
        self.session = Zeroizing::new(std::mem::take(&mut cut.session));
        history.reset(cut.prefix);
        history.wire_window = std::mem::take(&mut cut.wire_window);
        Ok(Some(cut))
    }

    #[cfg(test)]
    pub(crate) fn piece_at(&self) -> Result<u64> {
        self.book
            .as_ref()
            .context("missing book")?
            .piece_at(self.namespace)
    }
    pub(super) fn pieces(&self) -> Result<joint::Pieces> {
        if self.joint.slots.is_empty() {
            return Ok(Default::default());
        }
        let (joint, frames) = self.book.as_ref().context("missing shared file")?.pieces(
            self.namespace,
            self.generation,
            self.anchor,
        )?;
        ensure!(joint == self.joint, "inconsistent group");
        Ok(frames)
    }
    pub fn consolidate(&self) -> Result<()> {
        if let Some(book) = &self.book {
            book.consolidate()?;
        }
        Ok(())
    }
    pub fn view(&self) -> Result<View<'_>> {
        Ok(self.archive.as_ref().context("missing archive")?.view())
    }
    pub fn preview_cache(&self) -> Option<(u64, usize)> {
        None
    }
    pub fn alone(&self) -> bool {
        self.archive.is_some()
    }
    pub fn metadata_len(&self) -> Result<u64> {
        Ok(self.archive.as_ref().context("missing index")?.index_len())
    }
    pub fn compact_native(&mut self, history: &mut History) -> Result<u64> {
        ensure!(
            !self.uncertain && !self.running() && self.archive.is_some(),
            "store not idle"
        );
        let start = self.counts.written.load(Ordering::Relaxed);
        self.checkpoint(history)?;
        if self.credit > 0 {
            ensure!(
                self.pack(history, None, true)? && self.finish(history)?,
                "compaction not installed"
            );
        }
        Ok(self.counts.written.load(Ordering::Relaxed) - start)
    }
}
