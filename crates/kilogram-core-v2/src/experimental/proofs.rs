use super::*;
use crate::ranges::width;
type Entry = (Id, Id);
// Bitmap distinguishes the newly discharged subset on overlapping retries.
// Only rows already (or about to be) archived require explicit IDs on replay.
#[derive(Serialize, Deserialize)]
pub(crate) struct Applied {
    proof: RangeReceipt,
    members: [u64; 4],
    cold: Vec<Entry>,
}

impl Applied {
    pub(super) fn encode(
        proof: RangeReceipt,
        accepted: Vec<(u64, Id, Id)>,
        frozen: u64,
    ) -> Result<Self> {
        let (first, last) = (proof.bounds.first, proof.bounds.last);
        width(first, last)?;
        ensure!(!accepted.is_empty(), "empty proof");
        let mut members = [0; 4];
        let mut cold = Vec::new();
        let mut previous = 0;
        for (n, event, wire) in accepted {
            ensure!(
                (first..=last).contains(&n) && n > previous,
                "invalid proof members"
            );
            let i = (n - first) as usize;
            members[i / 64] |= 1 << (i % 64);
            if n <= frozen {
                cold.push((event, wire));
            }
            previous = n;
        }
        Ok(Self {
            proof,
            members,
            cold,
        })
    }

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ranges::Bounds;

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
