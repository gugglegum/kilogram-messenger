//! A segment is just consecutive, individually sealed Event, Projection and
//! lane values. Its only directory is the authenticated logical index. Only
//! the last lane position can extend it, in the same Work as the new row.
//! An older position still authenticates precisely its own immutable prefix.
use super::*;

const ROWS: u8 = 4;
const BYTES: usize = 8192;
const OVERHEAD: usize = 41;
const LANE: usize = 32 + OVERHEAD;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Position {
    pub address: Id,
    offset: u16,
    // Lane only. Bind the exact prefix preserved when extending the segment.
    tail: Option<(u8, Id)>,
}

impl Position {
    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.address);
        out.extend_from_slice(&self.offset.to_be_bytes());
        if let Some((count, digest)) = self.tail {
            out.push(count);
            out.extend_from_slice(&digest);
        } else {
            out.push(0);
        }
    }

    pub fn decode(r: &mut Reader<'_>, length: u64) -> Result<Self> {
        let address = r.id()?;
        let offset = r.u16()?;
        let tail = match r.byte()? {
            0 => None,
            n @ 1..=ROWS if length == 32 => Some((n, r.id()?)),
            _ => return Err(Error::Integrity("history segment count")),
        };
        let pos = Self {
            address,
            offset,
            tail,
        };
        pos.end(length)?;
        Ok(pos)
    }

    fn end(self, length: u64) -> Result<usize> {
        length
            .checked_add(u64::from(self.offset) + OVERHEAD as u64)
            .filter(|&n| n <= BYTES as u64)
            .map(|n| n as usize)
            .ok_or(Error::Integrity("history segment range"))
    }

    pub fn read(self, namespace: Namespace, bytes: &[u8], length: u64) -> Result<&[u8]> {
        let end = self.end(length)?;
        if bytes.len() > BYTES || end > bytes.len() {
            return Err(Error::Integrity("history segment size"));
        }
        match (namespace, self.tail) {
            (Namespace::Event | Namespace::Projection, None) => {}
            (Namespace::LaneA | Namespace::LaneB, Some((n, digest)))
                if length == 32
                    && (n < ROWS || end == bytes.len())
                    && blake3::hash(&bytes[..end]).as_bytes() == &digest => {}
            _ => return Err(Error::Integrity("history segment binding")),
        }
        Ok(&bytes[usize::from(self.offset)..end])
    }

    fn extend(self, namespace: Namespace, bytes: &[u8]) -> Result<Vec<u8>> {
        if self.end(32)? != bytes.len() {
            return Err(Error::Integrity("history segment stale tail"));
        }
        self.read(namespace, bytes, 32)?;
        Ok(bytes.to_vec())
    }
}

pub(super) struct Append {
    pub bytes: Vec<u8>,
    address: Id,
    count: u8,
}

impl Append {
    pub fn push(&mut self, namespace: Namespace, sealed: &[u8]) -> Result<Position> {
        if sealed.len() > BYTES - self.bytes.len() {
            return Err(Error::Bound("history segment"));
        }
        let offset = self.bytes.len() as u16;
        self.bytes.extend_from_slice(sealed);
        let tail = match namespace {
            Namespace::LaneA | Namespace::LaneB if sealed.len() == LANE => {
                Some((self.count, *blake3::hash(&self.bytes).as_bytes()))
            }
            Namespace::Event | Namespace::Projection => None,
            _ => return Err(Error::Integrity("history segment value")),
        };
        Ok(Position {
            address: self.address,
            offset,
            tail,
        })
    }
}

impl<
    'a,
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
> Work<'a, N, V>
{
    fn segment_address(&self, lane: Key) -> Result<Id> {
        self.crypto
            .address(lane.slot()? as u16, b"history-segment/v1", &lane.bytes)
    }

    fn active_segment(&mut self, c: u8, role: u8, ordinal: u64, need: usize) -> Result<Append> {
        let previous = history::lane(c, role, ordinal.checked_sub(1).ok_or(Error::Conflict)?)?;
        let prev = self
            .leaf_version(previous.slot()? as u16, previous.bytes)?
            .ok_or(Error::Integrity("missing preceding lane"))?;
        if let Some(pos) = prev.segment {
            let (count, _) = pos.tail.ok_or(Error::Integrity("history segment tail"))?;
            let first = ordinal
                .checked_sub(u64::from(count))
                .ok_or(Error::Conflict)?;
            if self.segment_address(history::lane(c, role, first)?)? != pos.address {
                return Err(Error::Integrity("history segment position"));
            }
            if count < ROWS && pos.end(32)? + need <= BYTES {
                let address = pos.address;
                let bytes = if let Some(raw) = self.changed.get(&address) {
                    pos.extend(previous.namespace, raw.as_deref().ok_or(Error::Conflict)?)?
                } else {
                    self.values_read += 1;
                    let raw = self
                        .values
                        .get(address.as_slice())
                        .map_err(db)?
                        .ok_or(Error::Integrity("missing history segment"))?;
                    let bytes = pos.extend(previous.namespace, raw.value())?;
                    self.original_values.remember(address, Some(bytes.len()));
                    if let Some(reads) = &mut self.tree.snapshot_reads {
                        reads.value(address, &bytes);
                    }
                    bytes
                };
                return Ok(Append {
                    bytes,
                    address,
                    count: count + 1,
                });
            }
        }
        // A genesis, prior standalone row or full tail starts a fresh segment.
        let address = self.segment_address(history::lane(c, role, ordinal)?)?;
        if self.changed.contains_key(&address)
            || self.values.get(address.as_slice()).map_err(db)?.is_some()
        {
            return Err(Error::Integrity("history segment already exists"));
        }
        self.original_values.remember(address, None);
        Ok(Append {
            bytes: Vec::with_capacity(need),
            address,
            count: 1,
        })
    }

    // Only called for new originals after validating the complete history plan.
    // Large rows retain the ordinary standalone representation. No backfill.
    pub(super) fn append_history_segment(
        &mut self,
        c: u8,
        role: u8,
        ordinal: u64,
        event: Id,
        puts: &mut BTreeMap<Key, Vec<u8>>,
    ) -> Result<()> {
        let keys = [
            Key::hash(c, Namespace::Event, event)?,
            Key::hash(c, Namespace::Projection, event)?,
            history::lane(c, role, ordinal)?,
        ];
        let mut need = 0;
        for key in &keys {
            need += puts.get(key).ok_or(Error::Conflict)?.len() + OVERHEAD;
        }
        if need > BYTES {
            return Ok(());
        }
        let mut append = self.active_segment(c, role, ordinal, need)?;
        for key in keys {
            let value = puts.remove(&key).ok_or(Error::Conflict)?;
            self.put_inner(key, &value, 0, false, Some(&mut append))?;
        }
        #[cfg(feature = "verification-scoped-fixture")]
        if std::env::var_os("KILOGRAM_TEST_DIRECT_DEPTH").is_some() {
            eprintln!(
                "DIRECT_SEGMENT role={role} ordinal={ordinal} count={} prior={} added={need} size={}",
                append.count,
                append.bytes.len() - need,
                append.bytes.len()
            );
        }
        self.change_value(append.address, Some(append.bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_slices_closed_prefix_and_corruption() -> Result<()> {
        let mut a = Append {
            bytes: Vec::new(),
            address: [7; 32],
            count: 1,
        };
        let mut rows = Vec::new();
        for n in 1..=ROWS {
            a.count = n;
            let event = a.push(Namespace::Event, &[n; 110])?;
            let display = a.push(Namespace::Projection, &[n + 1; 222])?;
            let lane = a.push(Namespace::LaneA, &[n + 2; LANE])?;
            let mut raw = vec![];
            lane.encode(&mut raw);
            let restored = Position::decode(&mut Reader::new(&raw), 32)?;
            assert!(lane == restored);
            assert!(Position::decode(&mut Reader::new(&raw), 33).is_err());
            assert_eq!(lane.extend(Namespace::LaneA, &a.bytes)?, a.bytes);
            rows.push((event, display, lane));
        }
        for (event, display, lane) in rows {
            let count = lane.tail.unwrap().0;
            assert_eq!(
                event.read(Namespace::Event, &a.bytes, 110 - OVERHEAD as u64)?,
                &[count; 110]
            );
            assert_eq!(
                display.read(Namespace::Projection, &a.bytes, 222 - OVERHEAD as u64)?,
                &[count + 1; 222]
            );
            assert_eq!(
                lane.read(Namespace::LaneA, &a.bytes, 32)?,
                &[count + 2; LANE]
            );
            assert!(lane.read(Namespace::Event, &a.bytes, 32).is_err());
            assert_eq!(
                lane.extend(Namespace::LaneA, &a.bytes).is_ok(),
                count == ROWS
            );
            let mut damaged = a.bytes.clone();
            damaged[0] ^= 1;
            assert!(lane.read(Namespace::LaneA, &damaged, 32).is_err());
            assert!(
                lane.read(Namespace::LaneA, &a.bytes[..lane.end(32)? - 1], 32)
                    .is_err()
            );
            if count == ROWS {
                damaged[0] ^= 1;
                damaged.push(0);
                assert!(lane.read(Namespace::LaneA, &damaged, 32).is_err());
            }
        }
        let limit = a.push(Namespace::Event, &vec![1; BYTES - a.bytes.len()])?;
        assert!(limit.end(u64::MAX).is_err());
        assert!(a.push(Namespace::Event, &[0; OVERHEAD]).is_err());
        Ok(())
    }
}
