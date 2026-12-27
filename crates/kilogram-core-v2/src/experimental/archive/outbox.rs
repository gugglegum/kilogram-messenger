//! Offline delivery is a temporary spool, independent of immutable text.
//! Only a committed root can reference a segment. A failed preparation can
//! leave at most the file for base.sent + 1. No directory walk on open.
use super::*;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Cleanup {
    retired: Vec<u64>,
    added: Option<(u64, u32)>,
}

pub(super) struct Spool {
    path: PathBuf,
    pub counts: Arc<crate::experimental::store_io::Counts>,
}

impl Spool {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.with_added_extension("kga"),
            counts: Arc::default(),
        }
    }
    fn name(&self, first: u64) -> PathBuf {
        self.path.join(format!("{first:016x}.kgw"))
    }
    fn remove(&self, first: u64) -> Result<()> {
        match std::fs::remove_file(self.name(first)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
    pub fn recover(&self, sent: u64, cleanup: &Cleanup, writable: bool) -> Result<()> {
        if let Some((first, len)) = cleanup.added {
            let metadata = self.name(first).symlink_metadata()?;
            ensure!(
                metadata.is_file() && metadata.len() == u64::from(len),
                "missing outbox segment"
            );
        }
        if writable {
            for &first in &cleanup.retired {
                ensure!(first > 0 && first <= sent, "outbox retirement boundary");
                self.remove(first)?;
            }
            if let Some(next) = sent.checked_add(1) {
                self.remove(next)?;
            }
        }
        Ok(())
    }
}

// One slot per ordinal of the frozen group. Equal offsets mean there was
// no envelope to spill. A late proof clears a bit, never rewrites siblings.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Segment {
    first: u64,
    token: Id,
    offsets: Vec<u32>,
    live: [u64; 4],
}

impl Segment {
    fn index(&self, n: u64) -> Result<usize> {
        let i = usize::try_from(n.checked_sub(self.first).context("outbox ordinal")?)?;
        ensure!(
            i < crate::MAX_ITEMS && i + 1 < self.offsets.len(),
            "wrong outbox ordinal"
        );
        Ok(i)
    }
    fn contains(&self, i: usize) -> bool {
        self.live[i / 64] & (1u64 << (i % 64)) != 0
    }
    fn next(&self, first: u64) -> Result<Option<u64>> {
        ensure!(
            (2..=crate::MAX_ITEMS + 1).contains(&self.offsets.len()),
            "outbox bounds"
        );
        let from = self.index(first.max(self.first))?;
        Ok((from..self.offsets.len() - 1)
            .find(|&i| self.contains(i))
            .map(|i| self.first + i as u64))
    }
    fn aad(&self, binding: Id, n: u64) -> Result<Id> {
        crate::digest(&("kilogram2.outbox.1", binding, self.token, n))
    }
}

impl View<'_> {
    pub fn next_pending(&self, mut first: u64) -> Result<Option<u64>> {
        while let Some((Key::Pending(last), value)) = self.lower_bound(Key::Pending(first))? {
            let Value::Pending(segment) = value else {
                bail!("invalid pending reference")
            };
            if let Some(n) = segment.next(first)? {
                return Ok(Some(n));
            }
            let Some(next) = last.checked_add(1) else {
                break;
            };
            first = next;
        }
        Ok(None)
    }

    pub(super) fn waiting(&self, n: u64) -> Result<Envelope> {
        let Some((Key::Pending(_), Value::Pending(segment))) = self.lower_bound(Key::Pending(n))?
        else {
            bail!("missing delivery state")
        };
        let i = segment.index(n)?;
        ensure!(segment.contains(i), "retired envelope");
        let offset = segment.offsets[i];
        let len = segment.offsets[i + 1]
            .checked_sub(offset)
            .context("outbox extent")? as usize;
        ensure!((FRAME_OVERHEAD..=MAX_RECORD).contains(&len), "outbox size");
        let path = self.archive.spool.name(segment.first);
        ensure!(path.symlink_metadata()?.is_file(), "invalid outbox file");
        let mut file = File::open(path)?;
        ensure!(
            file.metadata()?.len() == u64::from(*segment.offsets.last().context("missing offset")?),
            "outbox length"
        );
        file.seek(SeekFrom::Start(u64::from(offset)))?;
        let mut bytes = vec![0; len];
        file.read_exact(&mut bytes)?;
        let item: Envelope = decode(&unseal(
            &self.archive.cipher,
            &segment.aad(self.archive.binding, n)?,
            &bytes,
        )?)?;
        ensure!(item.number == n, "misplaced envelope");
        let mut reads = self.archive.reads.get();
        reads.envelopes += 1;
        reads.bytes += len as u64;
        self.archive.reads.set(reads);
        Ok(item)
    }

    // Key by the last covered number. Merge only adjacent rows of
    // this cut with the same statement. Never fill gaps on overlap.
    fn stage_proof(edits: &mut Edits, proof: &Receipt) {
        let n = proof.number;
        let value = if let Some(range) = proof.range() {
            let mut first = n;
            let prev = Key::Proof(n - 1);
            if let Some(Some(Value::Span(start, other))) = edits.get(&prev)
                && *other == range
            {
                first = *start;
                edits.remove(&prev);
            }
            Value::Span(first, range)
        } else {
            Value::Proof(proof.signature.clone())
        };
        edits.insert(Key::Proof(n), Some(value));
    }

    pub(super) fn deliveries(
        &self,
        history: &History,
        edits: &mut Edits,
        out: &mut Append,
    ) -> Result<Cleanup> {
        let mut change = Cleanup::default();
        let mut proofs: Vec<_> = history.late.iter().collect();
        proofs.sort_unstable_by_key(|(n, _)| **n);
        let mut groups = proofs.as_slice();
        while let Some((&n, _)) = groups.first().copied() {
            let Some((Key::Pending(last), Value::Pending(mut segment))) =
                self.lower_bound(Key::Pending(n))?
            else {
                bail!("absent outbox range")
            };
            let count = groups.partition_point(|(number, _)| **number <= last);
            ensure!(count > 0, "invalid outbox range");
            for &(&number, proof) in &groups[..count] {
                let i = segment.index(number)?;
                ensure!(segment.contains(i), "already retired");
                segment.live[i / 64] &= !(1u64 << (i % 64));
                out.acked += 1;
                Self::stage_proof(edits, proof);
            }
            groups = &groups[count..];
            let updated = if segment.live == [0; 4] {
                change.retired.push(segment.first);
                out.reclaimed += u64::from(*segment.offsets.last().context("outbox offsets")?);
                None
            } else {
                Some(Value::Pending(segment))
            };
            edits.insert(Key::Pending(last), updated);
        }
        if history.sent.is_empty() {
            return Ok(change);
        }
        ensure!(
            history.sent.len() <= crate::MAX_ITEMS,
            "oversize outbox group"
        );
        let first = history.sent[0].record.original.row.number;
        let mut segment = Segment {
            first,
            token: [0; 32],
            offsets: vec![0],
            live: [0; 4],
        };
        let mut bytes = Vec::new();
        for (i, sent) in history.sent.iter().enumerate() {
            let n = sent.record.original.row.number;
            match &sent.delivery {
                Delivery::Done(ack) => {
                    Self::stage_proof(edits, ack);
                }
                Delivery::Waiting(wire) => {
                    if bytes.is_empty() {
                        getrandom::fill(&mut segment.token)
                            .map_err(|_| anyhow::anyhow!("outbox token"))?;
                    }
                    bytes.extend(seal(
                        &self.archive.cipher,
                        &segment.aad(self.archive.binding, n)?,
                        wire,
                    )?);
                    segment.live[i / 64] |= 1u64 << (i % 64);
                }
            }
            segment.offsets.push(u32::try_from(bytes.len())?);
        }
        if !bytes.is_empty() {
            let spool = &self.archive.spool;
            let mut file = File::create_new(spool.name(first))?;
            let mut rest = bytes.as_slice();
            while !rest.is_empty() {
                let n = file.write(rest)?;
                ensure!(n != 0, "short outbox write");
                spool.counts.write(n);
                rest = &rest[n..];
            }
            file.sync_all()?;
            spool.counts.sync();
            change.added = Some((first, u32::try_from(bytes.len())?));
            out.spooled = bytes.len() as u64;
            let last = history.prefix().sent.number;
            edits.insert(Key::Pending(last), Some(Value::Pending(Box::new(segment))));
        }
        Ok(change)
    }
}
