//! Signed delivery for one contiguous interval. The signature covers all
//! ordered (original, ciphertext) pairs. An individual row can only refer
//! to this statement, never present its signature as an individual ACK.
use super::*;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Bounds {
    pub first: u64,
    pub last: u64,
    pub(super) commitment: Id,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RangeReceipt {
    pub(crate) bounds: Bounds,
    pub(crate) signature: Vec<u8>,
}

type Entry = (Id, Id);

fn width(first: u64, last: u64) -> Result<usize> {
    ensure!(
        first > 0 && first <= last && last - first < MAX_ITEMS as u64,
        "invalid signed range"
    );
    Ok((last - first + 1) as usize)
}

impl RangeReceipt {
    fn statement(&self, scope: Id, sender: DeviceId, receiver: DeviceId) -> Result<Id> {
        digest(&(
            "kilogram.experimental.direct.range.1",
            scope,
            sender,
            receiver,
            &self.bounds,
        ))
    }

    pub(crate) fn project(&self, number: u64, (event, envelope): Entry) -> Result<Receipt> {
        ensure!(
            (self.bounds.first..=self.bounds.last).contains(&number) && self.signature.len() == 64,
            "invalid receipt span"
        );
        Ok(Receipt {
            number,
            event,
            envelope,
            signature: self.signature.clone(),
            range: Some(self.bounds.clone()),
        })
    }
}

impl Receipt {
    pub fn range(&self) -> Option<RangeReceipt> {
        self.range.as_ref().map(|bounds| RangeReceipt {
            bounds: bounds.clone(),
            signature: self.signature.clone(),
        })
    }
}

// Bitmap distinguishes the newly discharged subset on overlapping retries.
// Only rows already (or about to be) archived require explicit IDs on replay.
#[derive(Serialize, Deserialize)]
pub(crate) struct Applied {
    proof: RangeReceipt,
    members: [u64; 4],
    cold: Vec<Entry>,
}

impl Applied {
    fn numbers(&self) -> impl Iterator<Item = u64> + '_ {
        let b = &self.proof.bounds;
        (b.first..=b.last)
            .enumerate()
            .filter_map(|(i, n)| (self.members[i / 64] & (1 << (i % 64)) != 0).then_some(n))
    }
    pub fn late(&self) -> Result<Vec<Receipt>> {
        self.numbers()
            .zip(self.cold.iter())
            .map(|(n, row)| self.proof.project(n, *row))
            .collect()
    }
    pub fn apply(&self, history: &mut History) -> Result<()> {
        let b = &self.proof.bounds;
        width(b.first, b.last)?;
        let expected = self
            .members
            .iter()
            .map(|m| m.count_ones() as usize)
            .sum::<usize>();
        ensure!(
            expected > 0 && self.cold.len() <= expected && self.numbers().count() == expected,
            "invalid proof members"
        );
        for (i, n) in self.numbers().enumerate() {
            let ids = if let Some(entry) = self.cold.get(i) {
                *entry
            } else {
                ensure!(n > history.base.sent.number, "missing archived proof entry");
                let row = &history.hot_sent(n)?.record;
                (row.event, row.wire)
            };
            history.finish(self.proof.project(n, ids)?)?;
        }
        Ok(())
    }
}

impl Owner {
    fn range_entries(&self, sent: bool, first: u64, last: u64) -> Result<Vec<Entry>> {
        let mut rows = Vec::with_capacity(width(first, last)?);
        let mut block = Vec::new();
        for n in (first..=last).rev() {
            let row = self.proof_record(sent, n, &mut block)?;
            rows.push((row.event, row.wire));
        }
        rows.reverse();
        Ok(rows)
    }

    pub fn range_receipt(&self, first: u64, last: u64) -> Result<RangeReceipt> {
        ensure!(last <= self.frontier()?.number, "unsaved interval");
        let commitment = digest(&self.range_entries(false, first, last)?)?;
        let mut proof = RangeReceipt {
            bounds: Bounds {
                first,
                last,
                commitment,
            },
            signature: vec![],
        };
        let signer = &self.profile.signer;
        proof.signature = signer
            .sign(&proof.statement(self.scope, self.profile.peer, signer.device_id())?)
            .to_vec();
        Ok(proof)
    }

    pub fn acknowledge_range(&mut self, proof: RangeReceipt) -> Result<()> {
        self.ready()?;
        let (first, last) = (proof.bounds.first, proof.bounds.last);
        width(first, last)?;
        ensure!(last <= self.history.prefix().sent.number, "unknown range");
        self.profile.peer.verify(
            &proof.statement(
                self.scope,
                self.profile.signer.device_id(),
                self.profile.peer,
            )?,
            &proof.signature,
        )?;
        let rows = self.range_entries(true, first, last)?;
        ensure!(
            digest(&rows)? == proof.bounds.commitment,
            "different originals or envelopes"
        );
        let mut members = [0u64; 4];
        for (i, n) in (first..=last).enumerate() {
            if matches!(self.delivery(n)?, Delivery::Waiting(_)) {
                members[i / 64] |= 1 << (i % 64);
            }
        }
        if members == [0; 4] {
            return Ok(());
        }
        self.store.rotate(&mut self.history, 0)?;
        self.invalidate_card()?;
        let frozen = self.store.frozen(self.history.base.sent.number);
        let mut applied = Applied {
            proof,
            members,
            cold: vec![],
        };
        applied.cold = applied
            .numbers()
            .take_while(|n| *n <= frozen)
            .map(|n| rows[(n - first) as usize])
            .collect();
        let batch = Batch::Range(applied);
        self.store.append(&batch)?;
        self.store.uncertain = true;
        let Batch::Range(saved) = batch else {
            unreachable!()
        };
        saved.apply(&mut self.history)?;
        self.store.uncertain = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_width_and_sparse_bitmap_at_last_ordinal() -> Result<()> {
        let last = u64::MAX;
        let first = last - 255;
        assert_eq!(width(first, last)?, 256);
        assert_eq!(width(last, last)?, 1);
        for (start, end) in [(0, 1), (2, 1), (first - 1, last)] {
            assert!(width(start, end).is_err());
        }
        let applied = Applied {
            proof: RangeReceipt {
                bounds: Bounds {
                    first,
                    last,
                    commitment: [0; 32],
                },
                signature: vec![],
            },
            members: [1 | (1 << 63), 1, 0, 1 << 63],
            cold: vec![],
        };
        assert_eq!(
            applied.numbers().collect::<Vec<_>>(),
            [first, first + 63, first + 64, last]
        );
        Ok(())
    }
}
