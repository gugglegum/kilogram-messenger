use super::*;
// Position and link come from the preceding authenticated row or
// from the block header. Signatures and wire digests stay byte exact.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct StoredIncoming {
    pub(crate) request: Request,
    pub(crate) text: String,
    pub(crate) signature: Vec<u8>,
    pub(crate) wire: Id,
}

impl From<&Incoming> for StoredIncoming {
    fn from(item: &Incoming) -> Self {
        Self {
            request: item.original.row.request,
            text: item.original.row.text.clone(),
            signature: item.original.signature.clone(),
            wire: item.wire,
        }
    }
}
impl StoredIncoming {
    pub(crate) fn expand(self, number: u64, previous: Option<Id>) -> Result<Incoming> {
        ensure!(
            number > 0 && self.signature.len() == 64 && (1..=MAX_TEXT).contains(&self.text.len()),
            "invalid stored original"
        );
        let row = Row {
            number,
            previous,
            request: self.request,
            text: self.text,
        };
        Ok(Incoming {
            original: Original {
                row,
                signature: self.signature,
            },
            wire: self.wire,
        })
    }
}

// Bounded dictionary per direction. Never feed compacted bytes to Olm.
pub(crate) const WIRE_WINDOW: usize = 160;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Outgoing {
    pub(crate) request: Request,
    pub(crate) text: String,
    pub(crate) signature: Vec<u8>,
    pub(crate) kind: u8,
    pub(crate) copied: u8,
    pub(crate) bytes: Vec<u8>,
}

// Only a commit changing the ratchet carries a session. No per-message
// intermediate session snapshots in a batch of incoming messages.
#[derive(Serialize, Deserialize)]
pub(crate) enum Batch {
    Start(Vec<u8>),
    Change {
        incoming: Vec<StoredIncoming>,
        outgoing: Vec<Outgoing>,
        session: store::SnapshotEdit,
    },
    Acks(Vec<SavedProof>),
    Range(Applied),
    #[cfg(not(feature = "redb-control"))]
    Linked(archive::Linked),
}

// For an original that must precede the proof in every possible replay,
// both IDs are already authenticated by the preceding journal frame.
// Keep the full receipt for older rows so startup never reads the archive.
#[derive(Serialize, Deserialize)]
pub(crate) enum SavedProof {
    Hot { number: u64, signature: Vec<u8> },
    Full(Receipt),
}

impl SavedProof {
    pub(crate) fn apply(self, history: &mut History) -> Result<()> {
        let ack = match self {
            Self::Full(proof) => proof,
            Self::Hot { number, signature } => {
                let sent = &history.hot_sent(number)?.record;
                Receipt {
                    number,
                    signature,
                    event: sent.event,
                    envelope: sent.wire,
                    range: None,
                }
            }
        };
        ensure!(ack.signature.len() == 64, "invalid receipt signature size");
        history.finish(ack)
    }
}

#[derive(Clone)]
pub(crate) struct Sent {
    pub(crate) record: Record,
    pub(crate) delivery: Delivery,
}

#[derive(Clone, Default)]
pub(crate) struct History {
    #[cfg(not(feature = "redb-control"))]
    pub(crate) blocks: Vec<archive::Hot>,
    pub(crate) base: Prefix,
    pub(crate) wire_window: Vec<u8>,
    pub(crate) sent: Vec<Sent>,
    pub(crate) received: Vec<Record>,
    pub(crate) requests: HashMap<Request, usize>,
    pub(crate) highest_proven: u64,
    pub(crate) outstanding: BTreeSet<u64>,
    // Authenticated, already accepted ACKs for envelopes in the archive.
    pub(crate) late: HashMap<u64, Receipt>,
}

impl History {
    pub(crate) fn linked_bytes(&self) -> u64 {
        #[cfg(feature = "redb-control")]
        {
            0
        }
        #[cfg(not(feature = "redb-control"))]
        {
            self.blocks.iter().map(archive::Hot::size).sum()
        }
    }

    pub(crate) fn reset(&mut self, base: Prefix) {
        *self = Self {
            base,
            highest_proven: base.highest_proven,
            ..Self::default()
        };
    }

    // The suffix can include both new sends and ACKs for the frozen prefix.
    // Reindex only live hot records, without decrypting the suffix again.
    pub(crate) fn rebase(&mut self, base: Prefix, late: HashMap<u64, Receipt>) -> Result<()> {
        let tip = self.prefix();
        let sent = usize::try_from(
            base.sent
                .number
                .checked_sub(self.base.sent.number)
                .context("outgoing regression")?,
        )?;
        let received = usize::try_from(
            base.received
                .number
                .checked_sub(self.base.received.number)
                .context("incoming regression")?,
        )?;
        ensure!(
            sent <= self.sent.len()
                && received <= self.received.len()
                && late.len() <= base.outstanding,
            "wrong checkpoint prefix"
        );
        // Linked appends are disabled while a prefix is frozen.
        #[cfg(not(feature = "redb-control"))]
        self.blocks.clear();
        self.sent.drain(..sent);
        self.received.drain(..received);
        self.outstanding.retain(|n| *n > base.sent.number);
        self.requests = self
            .sent
            .iter()
            .enumerate()
            .map(|(i, s)| (s.record.original.row.request, i))
            .collect();
        self.late = late;
        self.base = base;
        ensure!(self.prefix() == tip, "checkpoint changed live state");
        Ok(())
    }

    pub(crate) fn prefix(&self) -> Prefix {
        let tip = |last: &Record| Frontier {
            number: last.original.row.number,
            event: Some(last.event),
        };
        Prefix {
            sent: self
                .sent
                .last()
                .map(|s| tip(&s.record))
                .unwrap_or(self.base.sent),
            received: self.received.last().map(tip).unwrap_or(self.base.received),
            highest_proven: self.highest_proven,
            outstanding: self.base.outstanding - self.late.len() + self.outstanding.len(),
        }
    }

    pub(crate) fn hot_sent(&self, n: u64) -> Result<&Sent> {
        self.sent
            .get(index(
                n.checked_sub(self.base.sent.number).context("archived")?,
            )?)
            .context("unknown outgoing")
    }

    pub(crate) fn insert_sent(&mut self, data: Outgoing) -> Result<()> {
        // The authenticated predecessor already fixes the next sequence
        // and link. Replaying a send never signs or encrypts it again.
        let prior = self.prefix().sent;
        let number = prior.number.checked_add(1).context("outgoing exhausted")?;
        let row = Row {
            number,
            previous: prior.event,
            request: data.request,
            text: data.text,
        };
        ensure!(
            !self.requests.contains_key(&row.request)
                && !row.text.is_empty()
                && row.text.len() <= MAX_TEXT,
            "inconsistent outgoing"
        );
        let prefix = self
            .wire_window
            .get(..usize::from(data.copied))
            .context("wire prefix unavailable")?;
        ensure!(
            prefix.len() + data.bytes.len() <= MAX_BYTES,
            "envelope size"
        );
        let mut bytes = Vec::with_capacity(prefix.len() + data.bytes.len());
        bytes.extend_from_slice(prefix);
        bytes.extend_from_slice(&data.bytes);
        self.wire_window.clear();
        self.wire_window
            .extend_from_slice(&bytes[..bytes.len().min(WIRE_WINDOW)]);
        let envelope = Envelope {
            number,
            kind: data.kind,
            bytes,
        };
        self.requests.insert(row.request, self.sent.len());
        self.outstanding.insert(row.number);
        self.sent.push(Sent {
            record: Record::new(
                Original {
                    row,
                    signature: data.signature,
                },
                digest(&envelope)?,
            )?,
            delivery: Delivery::Waiting(envelope),
        });
        Ok(())
    }

    pub(crate) fn insert_received(&mut self, data: Incoming) -> Result<()> {
        let prior = self.prefix().received;
        ensure!(
            prior.number.checked_add(1) == Some(data.original.row.number)
                && data.original.row.previous == prior.event,
            "inconsistent incoming"
        );
        self.received.push(Record::new(data.original, data.wire)?);
        Ok(())
    }

    pub(crate) fn finish(&mut self, ack: Receipt) -> Result<()> {
        let n = ack.number;
        ensure!(n > 0, "invalid ACK");
        if n <= self.base.sent.number {
            // Live acceptance checked the signed ACK against the exact row.
            // Replaying the sealed change never needs to fetch that row.
            ensure!(
                self.late.len() < self.base.outstanding && !self.late.contains_key(&n),
                "invalid late ACK"
            );
            self.late.insert(n, ack);
        } else {
            let sent = self
                .sent
                .get_mut(index(n - self.base.sent.number)?)
                .context("missing message")?;
            ensure!(
                matches!(sent.delivery, Delivery::Waiting(_))
                    && ack.event == sent.record.event
                    && ack.envelope == sent.record.wire,
                "invalid durable ack"
            );
            self.outstanding.remove(&n);
            sent.delivery = Delivery::Done(ack);
        }
        self.highest_proven = self.highest_proven.max(n);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
