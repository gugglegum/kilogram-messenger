//! Two bounded generations. The published root selects exactly one, never
//! whichever file happens to be longer or has the newest timestamp.
use super::*;
use std::io::{Seek, SeekFrom};

const FOOTER: u64 = FRAME_OVERHEAD as u64;

pub(super) struct Files {
    slots: [File; 2],
    counts: Arc<store_io::Counts>,
}

impl Files {
    pub(super) fn open(path: &Path, access: Access, counts: Arc<store_io::Counts>) -> Result<Self> {
        Self::pair(path, access, counts, [".kgj0", ".kgj1"])
    }
    pub(super) fn pair(
        path: &Path,
        access: Access,
        counts: Arc<store_io::Counts>,
        names: [&str; 2],
    ) -> Result<Self> {
        let open = |suffix: &str| -> Result<File> {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            let f = OpenOptions::new()
                .read(true)
                .write(access != Access::Browse)
                .create_new(access == Access::Create)
                .open(name)?;
            if access == Access::Browse {
                f.try_lock_shared()
            } else {
                f.try_lock()
            }
            .context("journal already open")?;
            Ok(f)
        };
        Ok(Self {
            slots: [open(names[0])?, open(names[1])?],
            counts,
        })
    }

    pub(super) fn file(&self, generation: u64) -> &File {
        &self.slots[(generation & 1) as usize]
    }

    pub(super) fn clear(&self, generation: u64) -> Result<()> {
        let f = self.file(generation);
        if f.metadata()?.len() != 0 {
            f.set_len(0)?;
            self.counts.resize();
            f.sync_all()?;
            self.counts.sync();
        }
        Ok(())
    }

    pub(super) fn write(&self, mut file: &File, pos: u64, bytes: &[u8]) -> Result<()> {
        file.seek(SeekFrom::Start(pos))?;

        let mut rest = bytes;
        while !rest.is_empty() {
            let n = file.write(rest)?;
            ensure!(n != 0, "short journal write");
            self.counts.write(n);
            rest = &rest[n..];
        }
        Ok(())
    }

    pub(super) fn read(&self, generation: u64) -> Result<Vec<u8>> {
        let mut f = self.file(generation);
        let len = f.metadata()?.len();
        ensure!(
            (FOOTER..=FOOTER + CUT_BYTES + MAX_FRAME as u64).contains(&len),
            "journal size"
        );
        let mut data = vec![0; len as usize];
        f.rewind()?;
        f.read_exact(&mut data)?;
        Ok(data)
    }

    pub(super) fn sync(&self, generation: u64) -> Result<()> {
        self.file(generation).sync_all()?;
        self.counts.sync();
        Ok(())
    }
}

// All three fields are already known at append/transfer and reconstructed
// during bounded replay. Authenticate them without duplicating their bytes.
pub(super) fn aad(anchor: Id, stats: Stats, chain: Id) -> Result<Id> {
    crate::digest(&("kilogram.segmented.tail.2", anchor, stats, chain))
}

pub(super) fn footer(
    cipher: &XChaCha20Poly1305,
    anchor: Id,
    stats: Stats,
    chain: Id,
) -> Result<Vec<u8>> {
    let data = seal(cipher, &aad(anchor, stats, chain)?, &())?;
    ensure!(data.len() as u64 == FOOTER, "journal footer");
    Ok(data)
}

pub(super) fn frame(data: &[u8]) -> Result<(&[u8], &[u8])> {
    let size = u32::from_le_bytes(data.get(..4).context("incomplete frame")?.try_into()?) as usize;
    ensure!(
        (FRAME_OVERHEAD..=MAX_FRAME).contains(&size) && size <= data.len(),
        "invalid journal frame"
    );
    Ok(data.split_at(size))
}

impl Store {
    pub(super) fn open_tail(
        &mut self,
        files: Files,
        access: Access,
        history: &mut History,
    ) -> Result<()> {
        if access == Access::Create {
            #[cfg(not(feature = "redb-control"))]
            self.create_root()?;
            #[cfg(feature = "redb-control")]
            {
                let Medium::Table(db) = &self.medium else {
                    anyhow::bail!("missing database")
                };
                let tip = seal(
                    &self.cipher,
                    &self.tip_aad,
                    &(self.stats, self.chain, self.anchor, &self.joint),
                )?;
                let tx = db.begin_write()?;
                ensure!(
                    tx.open_table(HEAD)?
                        .insert(self.head_key(TIP).as_slice(), tip.as_slice())?
                        .is_none(),
                    "profile already exists"
                );
                tx.commit()?;
            }
        } else {
            let data = files.read(self.generation)?;
            self.opening.hot_read_bytes += data.len() as u64 + self.joint.bytes;
            let (body, committed) = self.assemble(&data, self.pieces()?)?;
            let rest = &data[committed..];
            let mut rows = body.as_slice();
            while !rows.is_empty() {
                let (record, following) = frame(rows)?;
                self.read(record, history, true)?;
                rows = following;
            }
            ensure!(self.stats.commits > 0, "empty journal");
            // Only a prefix of one unpublished extension can follow a
            // verified current marker. A preview never alters either slot.
            ensure!(
                rest.is_empty()
                    || (rest.len() <= MAX_FRAME
                        && self.tail().commits < CUT_COMMITS
                        && self.tail().sealed_bytes < CUT_BYTES),
                "unexpected journal extension"
            );
            self.opening.unpublished_bytes = rest.len() as u64;
            if access != Access::Browse {
                if !rest.is_empty() {
                    files.file(self.generation).set_len(committed as u64)?;
                    files.counts.resize();
                }
                files.sync(self.generation)?;
                files.clear(self.generation ^ 1)?;
            }
        }
        self.logs = Some(files);
        Ok(())
    }

    // A group commit may fall between two ordinary records, or after
    // the last physical footer. Verify that footer at its exact old
    // position before accepting any trailing profile records.
    fn assemble(&self, data: &[u8], mut pieces: joint::Pieces) -> Result<(Vec<u8>, usize)> {
        let mut rest = data;
        let mut body = Vec::with_capacity(data.len());
        let mut count = 0u16;
        let mut chain = self.base_chain;
        loop {
            let (record, next) = frame(rest)?;
            let marker = record.len() == FRAME_OVERHEAD;
            if marker {
                let stats = Stats {
                    commits: self
                        .base
                        .commits
                        .checked_add(count.into())
                        .context("ordinal")?,
                    sealed_bytes: self
                        .base
                        .sealed_bytes
                        .checked_add(body.len() as u64)
                        .context("offset")?,
                };
                let bytes = unseal(&self.cipher, &aad(self.anchor, stats, chain)?, record)
                    .context("mismatched journal suffix")?;
                ensure!(bytes.is_empty(), "journal footer");
            }
            while pieces.front().is_some_and(|(pos, _)| *pos == count) {
                let (_, bytes) = pieces.pop_front().context("missing piece")?;
                ensure!(frame(&bytes)?.1.is_empty(), "trailing profile data");
                body.extend_from_slice(&bytes);
                count += 1;
            }
            if marker {
                ensure!(pieces.is_empty(), "shared journal gap");
                return Ok((body, data.len() - next.len()));
            }
            ensure!(u64::from(count) < CUT_COMMITS, "too many frames");
            // Only the final physical record supplies the footer binding.
            if frame(next)?.0.len() == FRAME_OVERHEAD {
                chain = *blake3::hash(record).as_bytes();
            }
            body.extend_from_slice(record);
            count += 1;
            rest = next;
        }
    }

    pub(super) fn journal_append(&self, frame: &[u8], next: (Stats, Id)) -> Result<()> {
        let files = self.logs.as_ref().context("missing journal")?;
        let file = files.file(self.generation);
        let end = FOOTER + self.tail().sealed_bytes - self.joint.bytes;
        ensure!(
            file.metadata()?.len() == if self.stats.commits == 0 { 0 } else { end },
            "journal changed"
        );
        ensure!(frame.len() > FRAME_OVERHEAD, "empty journal record");
        let tag = footer(&self.cipher, self.anchor, next.0, next.1)?;
        if self.stats.commits == 0 {
            // No prior message exists until initialization completes.
            let mut bytes = frame.to_vec();
            bytes.extend_from_slice(&tag);
            files.write(file, 0, &bytes)?;
        } else {
            // Preserve the entire old authenticated tip during extension.
            // Until publication the new frame lacks its first 44 bytes.
            // Overwrite exactly one marker last, without allocating an
            // extra record, keeping a single sync before external effects.
            let (header, tail) = frame.split_at(FRAME_OVERHEAD);
            let mut extension = Vec::with_capacity(frame.len());
            extension.extend_from_slice(tail);
            extension.extend_from_slice(&tag);
            #[cfg(test)]
            if let Some(Fault::InterruptedExtension(n)) = self.fault {
                files.write(file, end, &extension[..n.min(extension.len())])?;
                anyhow::bail!("interrupted journal extension");
            }
            files.write(file, end, &extension)?;
            files.write(file, end - FOOTER, header)?;
        }
        #[cfg(test)]
        if matches!(self.fault, Some(Fault::BeforeSync)) {
            anyhow::bail!("injected before sync");
        }
        files.sync(self.generation)
    }

    // Only the suffix appended concurrently with the packing job survives.
    // Verify every transferred frame before discarding the old generation.
    pub(super) fn transfer(
        &self,
        cut: Stats,
        last: Id,
        anchor: Id,
        pieces: joint::Pieces,
    ) -> Result<()> {
        let files = self.logs.as_ref().context("missing journal")?;
        let data = files.read(self.generation)?;
        let (body, committed) = self.assemble(&data, pieces)?;
        ensure!(
            committed == data.len() && body.len() as u64 == self.tail().sealed_bytes,
            "journal suffix length"
        );
        let (stats, chain) = (self.stats, self.chain);
        let suffix = body
            .get((cut.sealed_bytes - self.base.sealed_bytes) as usize..)
            .context("cut beyond log")?;
        let mut rest = suffix;
        let mut prev = last;
        let mut n = cut.commits;
        while !rest.is_empty() {
            let (data, next) = frame(rest)?;
            unseal(&self.cipher, &prev, data)?;
            prev = *blake3::hash(data).as_bytes();
            n = n.checked_add(1).context("sequence overflow")?;
            rest = next;
        }
        ensure!(prev == chain && n == stats.commits, "wrong journal suffix");
        let slot = self.generation ^ 1;
        files.clear(slot)?;
        let mut next = suffix.to_vec();
        next.extend_from_slice(&footer(&self.cipher, anchor, stats, chain)?);
        files.write(files.file(slot), 0, &next)?;
        files.sync(slot)
    }
}
