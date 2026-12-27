//! Signed delivery for one contiguous interval. The signature covers all
//! ordered (original, ciphertext) pairs. An individual row can only refer
//! to this statement, never present its signature as an individual ACK.
use super::*;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Bounds {
    pub first: u64,
    pub last: u64,
    pub(crate) commitment: Id,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RangeReceipt {
    pub(crate) bounds: Bounds,
    pub(crate) signature: Vec<u8>,
}

type Entry = (Id, Id);

pub(crate) fn width(first: u64, last: u64) -> Result<usize> {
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

    /// Reconstruct one entry for storage from an already verified range.
    /// This does not verify a peer signature or assert membership by itself.
    pub fn project(&self, number: u64, (event, envelope): Entry) -> Result<Receipt> {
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

impl<D: DialogStore> Dialog<D> {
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
        ensure!(last <= self.storage.prefix().sent.number, "unknown range");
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
        let mut accepted = Vec::new();
        for (n, (event, envelope)) in (first..=last).zip(rows) {
            if matches!(self.delivery(n)?, Delivery::Waiting(_)) {
                accepted.push((n, event, envelope));
            }
        }
        if accepted.is_empty() {
            return Ok(());
        }
        self.write(Change::Range { proof, accepted })
    }
}
