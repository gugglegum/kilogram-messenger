//! Bodies large enough to warrant a file go directly into their final
//! archive representation. Before checkpoint the journal owns the links,
//! afterwards the index does. There is no second write of these bodies.
use super::*;
use crate::Incoming;
use crate::experimental::replay::Outgoing;
use crate::experimental::{
    Batch,
    store::{JournalCost, SnapshotEdit},
};

const MIN_BODY: usize = 4096;
// Reserve room in the 128-name crash recovery window for normal packing
// and deletion. One more batch is bounded by MAX_BYTES and MAX_ITEMS.
const HOT_BLOCKS: usize = 64;
const HOT_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Hot {
    sent: bool,
    last: u64,
    link: Link,
}

impl Hot {
    pub(crate) fn size(&self) -> u64 {
        u64::from(self.link.size)
    }
}

#[derive(Serialize, Deserialize)]
struct Wire {
    kind: u8,
    copied: u8,
    bytes: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Linked {
    pub(crate) blocks: Vec<Hot>,
    wires: Vec<Wire>,
    pub(crate) session: SnapshotEdit,
    // Observability only, never persisted or needed during replay.
    #[serde(skip)]
    rows: usize,
    #[serde(skip)]
    text: usize,
}

impl History {
    pub(crate) fn covered(&self, sent: bool) -> u64 {
        self.blocks
            .iter()
            .rev()
            .find(|h| h.sent == sent)
            .map_or_else(
                || {
                    if sent {
                        self.base.sent.number
                    } else {
                        self.base.received.number
                    }
                },
                |h| h.last,
            )
    }

    fn extendable(&self, sent: bool) -> bool {
        let p = self.prefix();
        self.covered(sent)
            == if sent {
                p.sent.number
            } else {
                p.received.number
            }
    }
}

impl Archive {
    pub(super) fn after_linked(&self, history: &History) -> Result<u64> {
        self.root
            .end
            .checked_add(history.blocks.len() as u64)
            .context("linked overflow")
    }

    pub(crate) fn stage_linked(&self, history: &History, batch: &Batch) -> Result<Option<Linked>> {
        let Batch::Change {
            incoming,
            outgoing,
            session,
        } = batch
        else {
            bail!("expected a change")
        };
        let sent = !outgoing.is_empty();
        // Leave mixed commits, inline suffixes and tiny rows alone. No
        // per-text file or second barrier for ordinary short messages.
        let rows = incoming.len() + outgoing.len();
        let text = incoming.iter().map(|r| r.text.len()).sum::<usize>()
            + outgoing.iter().map(|r| r.text.len()).sum::<usize>();
        if (sent && !incoming.is_empty())
            || text + rows * (16 + 64 + 32) < MIN_BODY
            || !history.extendable(sent)
            || (rows == 1 && text < BLOCK)
            // Bound before any I/O. A batch has <= 64 KiB of payload
            // plus at most 256 records and their block headers.
            || history.blocks.len() + 8 > HOT_BLOCKS
            || history.linked_bytes() + 128 * 1024 > HOT_BYTES
        {
            return Ok(None);
        }
        let mut scratch = History::default();
        scratch.reset(history.prefix());
        scratch.wire_window.clone_from(&history.wire_window);
        for item in incoming {
            let prev = scratch.prefix().received;
            scratch.insert_received(item.clone().expand(
                prev.number.checked_add(1).context("incoming exhausted")?,
                prev.event,
            )?)?;
        }
        for item in outgoing {
            scratch.insert_sent(item.clone())?;
        }
        let start = self.after_linked(history)?;
        // A previous failed worker can leave an unpublished suffix.
        self.discard_unused(history)?;
        let mut out = Append {
            end: start,
            ..Append::default()
        };
        let mut edits = Edits::new();
        let records = scratch
            .received
            .iter()
            .chain(scratch.sent.iter().map(|s| &s.record));
        self.view()
            .pack(sent, records, &mut None, &mut edits, &mut out)?;
        if history.blocks.len() + edits.len() > HOT_BLOCKS
            || history.linked_bytes() + out.written > HOT_BYTES
        {
            self.file.rollback(start)?;
            return Ok(None);
        }
        let mut blocks = Vec::new();
        for (k, v) in edits {
            let (Key::Sent(last) | Key::Received(last), Some(Value::Block(link))) = (k, v) else {
                bail!("expected history block")
            };
            ensure!(link.at == start + blocks.len() as u64, "linked order");
            blocks.push(Hot { sent, last, link });
        }
        ensure!(!blocks.is_empty(), "empty link set");
        let wires = outgoing
            .iter()
            .map(|o| Wire {
                kind: o.kind,
                copied: o.copied,
                bytes: o.bytes.clone(),
            })
            .collect();
        Ok(Some(Linked {
            blocks,
            wires,
            session: session.clone(),
            rows,
            text,
        }))
    }

    pub(super) fn adopt(
        &self,
        history: &History,
        edits: &mut Edits,
        out: &mut Append,
    ) -> Result<(usize, usize)> {
        for h in &history.blocks {
            ensure!(h.link.at == out.end, "invalid staged interval");
            // Refuse to publish a new root over a lost or corrupted body.
            self.file.read(h.link)?;
            let key = if h.sent {
                Key::Sent(h.last)
            } else {
                Key::Received(h.last)
            };
            ensure!(
                edits.insert(key, Some(Value::Block(h.link))).is_none(),
                "duplicate block"
            );
            out.end = out.end.checked_add(1).context("archive overflow")?;
            out.last = Some(h.link);
        }
        let sent = usize::try_from(
            history
                .covered(true)
                .checked_sub(history.base.sent.number)
                .context("sent bounds")?,
        )?;
        let received = usize::try_from(
            history
                .covered(false)
                .checked_sub(history.base.received.number)
                .context("received bounds")?,
        )?;
        ensure!(
            sent <= history.sent.len() && received <= history.received.len(),
            "invalid linked prefix"
        );
        Ok((sent, received))
    }
}

impl Linked {
    pub(crate) fn account(&self, cost: &mut JournalCost, body: u64, next_len: usize) {
        cost.linked_rows += self.rows as u64;
        cost.linked_text += self.text as u64;
        cost.linked_bytes += self.blocks.iter().map(Hot::size).sum::<u64>();
        let wires = self.wires.iter().map(|r| r.bytes.len() as u64).sum::<u64>();
        cost.session_changes += self.session.change.len() as u64;
        cost.session_saved += (next_len - self.session.change.len()) as u64;
        cost.prekey_messages += self.wires.iter().filter(|r| r.kind == 0).count() as u64;
        cost.prefix_saved += self.wires.iter().map(|r| u64::from(r.copied)).sum::<u64>();
        cost.wire_suffixes += wires;
        cost.encoding += body - wires - self.session.change.len() as u64;
    }

    pub(crate) fn replay(&self, archive: &Archive, history: &mut History) -> Result<u64> {
        let sent = !self.wires.is_empty();
        ensure!(
            !self.blocks.is_empty()
                && history.extendable(sent)
                && self.wires.len() <= crate::MAX_READY
                && history.blocks.len() + self.blocks.len() <= HOT_BLOCKS,
            "bad linked changes"
        );
        let bytes = self.blocks.iter().map(Hot::size).sum::<u64>();
        ensure!(
            bytes + history.linked_bytes() <= HOT_BYTES,
            "hot block limit"
        );
        let mut wires = self.wires.iter();
        let mut count = 0;
        for h in &self.blocks {
            ensure!(
                sent == h.sent && h.link.at == archive.after_linked(history)?,
                "linked sequence"
            );
            let raw = archive.file.read(h.link)?;
            let block: Block = decode(&unseal(&archive.cipher, &archive.binding, &raw)?)?;
            let tip = history.prefix();
            let prior = if sent { tip.sent } else { tip.received };
            count += block.rows.len();
            ensure!(
                !block.rows.is_empty()
                    && count <= crate::MAX_ITEMS
                    && prior.number.checked_add(1) == Some(block.first)
                    && prior.event == block.previous
                    && prior.number.checked_add(block.rows.len() as u64) == Some(h.last),
                "linked position"
            );
            for item in block.expand()? {
                let Archived::Live(record) = item else {
                    bail!("expected live row")
                };
                if sent {
                    let wire = wires.next().context("missing wire")?;
                    let row = record.original.row;
                    history.insert_sent(Outgoing {
                        request: row.request,
                        text: row.text,
                        signature: record.original.signature,
                        kind: wire.kind,
                        copied: wire.copied,
                        bytes: wire.bytes.clone(),
                    })?;
                    ensure!(
                        history.hot_sent(row.number)?.record.wire == record.wire,
                        "linked envelope mismatch"
                    );
                } else {
                    history.insert_received(Incoming {
                        original: record.original,
                        wire: record.wire,
                    })?;
                }
            }
            history.blocks.push(*h);
        }
        ensure!(wires.next().is_none(), "unused linked wire");
        Ok(bytes)
    }
}
