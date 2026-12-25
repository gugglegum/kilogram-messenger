//! Bounded, authenticated owner reads. No generic writable handle escapes.
use super::*;

pub struct RuntimeQueueItem {
    pub sequence: u64,
    pub request: [u8; 16],
    pub body: HistoryBody,
}
pub struct RuntimeSource {
    pub id: Id,
    pub role: u8,
    pub ordinal: u64,
    pub raw: Vec<u8>,
}
pub struct RuntimeFrontiers {
    pub next: [u64; 2],
    pub tails: [Option<Id>; 2],
}
pub struct RuntimeReceipt {
    pub ordinal: u64,
    pub id: Id,
    pub raw: Vec<u8>,
}
pub struct RuntimeRepairState {
    pub repair_free: u64,
    pub outstanding: u64,
    pub pending: u64,
    pub head: Option<u64>,
    pub grant: Option<(Id, u64, u64, [u8; 32])>,
}
#[derive(serde::Serialize)]
pub struct RuntimeCounts {
    pub sources: u64,
    pub queued: u64,
    pub debt: u64,
    pub pending: u64,
    pub receipts: [u64; 2],
}
macro_rules! read_work {
    ($this:ident, $w:ident, $body:block) => {{
        if $this.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        let tx = $this.store.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut $w = Work::new(
            &nodes,
            &values,
            &$this.store.crypto,
            $this.store.root.clone(),
        );
        $w.tree.enable_read_reuse();
        $body
    }};
}
impl RuntimeRepository {
    pub fn pending_status(&self, c: u8) -> Result<(u64, bool)> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        Ok(self.store.root.ledger(c)?.pending_status())
    }

    pub fn counts(&self, c: u8) -> Result<RuntimeCounts> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        self.store.root.context_id(c)?;
        let count = |ns| -> Result<u64> {
            let k = Key::ordinal(c, ns, 0)?;
            Ok(self.store.root.roots[k.slot()?].count)
        };
        Ok(RuntimeCounts {
            sources: self.store.root.roots[Key::hash(c, Namespace::Event, [0; 32])?.slot()?].count,
            queued: count(Namespace::Queue)?,
            debt: count(Namespace::Undelivered)?,
            pending: count(Namespace::Pending)?,
            receipts: [count(Namespace::ReceiptA)?, count(Namespace::ReceiptB)?],
        })
    }
    pub fn repair_state(&mut self, c: u8) -> Result<RuntimeRepairState> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        let mut state = self.store.root.ledger(c)?.runtime_state();
        if scoped_contacts::ScopedSlot::from_tag(c).is_none() {
            return Ok(state);
        }
        read_work!(self, w, {
            let Some(epoch) = w.scoped_active_boundary(c)? else { return Ok(state); };
            let base = epoch.position(1 - epoch.role, 0)?;
            let relative = |ordinal: u64| ordinal.checked_sub(base)
                .ok_or(Error::Integrity("scoped repair position"));
            state.head = state.head.map(relative).transpose()?;
            if let Some((id, start, end, available)) = state.grant {
                state.grant = Some((id, relative(start)?, relative(end)?, available));
            }
            Ok(state)
        })
    }
    pub fn installed(&mut self, c: u8) -> Result<bool> {
        read_work!(self, w, { Ok(w.runtime_record(c, b"spec")?.is_some()) })
    }
    /// One authenticated read snapshot for the text command's preflight.
    /// Existing requests must still be resolved before enforcing live policy.
    pub fn text_queue_input(
        &mut self,
        c: u8,
        request: [u8; 16],
    ) -> Result<Option<(RuntimeSnapshot, Option<(HistoryRequestOutcome, String)>)>> {
        read_work!(self, w, {
            if w.runtime_record(c, b"spec")?.is_none() {
                return Ok(None);
            }
            let snapshot = self.snapshot_in(c, &mut w)?;
            let previous = if snapshot.head.phase == 3 {
                match w.runtime_request(c, request)? {
                    Some((outcome, HistoryBody::Text(text))) => Some((outcome, text)),
                    Some(_) => return Err(Error::Conflict),
                    None => None,
                }
            } else {
                None
            };
            Ok(Some((snapshot, previous)))
        })
    }

    pub fn native(&mut self, c: u8) -> Result<Option<Vec<u8>>> {
        let snapshot = self.snapshot(c)?;
        if snapshot.head.phase < 3
            && self.store.root.roots[Key::hash(c, Namespace::Native, [0; 32])?.slot()?].count != 0
        {
            return Err(Error::Integrity("pre-session authoritative Native"));
        }
        if snapshot.head.phase == 3 && snapshot.pre_native.is_some() {
            return Err(Error::Integrity("duplicate pre-session Native"));
        }
        let raw = if snapshot.head.phase < 3 {
            snapshot.pre_native
        } else {
            self.store
                .history_checkpoint(c, snapshot.root_generation)?
                .native
                .map(|r| r.blob)
        };
        if snapshot.head.native_hash != raw.as_ref().map(|v| *blake3::hash(v).as_bytes()) {
            return Err(Error::Integrity("runtime Native Head link"));
        }
        Ok(raw)
    }
    pub fn seen(&mut self, c: u8, role: u8, key: Id) -> Result<Option<HistorySeenRecord>> {
        self.store.history_seen(c, self.generation(), role, key)
    }
    pub fn request(
        &mut self,
        c: u8,
        request: [u8; 16],
    ) -> Result<Option<(HistoryRequestOutcome, String)>> {
        self.request_body(c, request)?.map(|(outcome, body)| match body {
            HistoryBody::Text(text) => Ok((outcome, text)),
            _ => Err(Error::Conflict),
        }).transpose()
    }
    pub fn request_body(&mut self, c: u8, request: [u8; 16]) -> Result<Option<(HistoryRequestOutcome, HistoryBody)>> {
        read_work!(self, w, { w.runtime_request(c, request) })
    }
    /// 0 queued, 1 materialized, 2 durably acknowledged by the opposite receiver.
    pub fn request_delivery(&mut self, c: u8, request: [u8; 16]) -> Result<Option<u8>> {
        // Prove the request, exact original and receipt/debt against a
        // single read snapshot. Plaintext reuse ends with this transaction.
        read_work!(self, w, {
            w.with_checked_links(|w| {
                let Some((outcome, _)) = w.runtime_request(c, request)? else {
                    return Ok(None);
                };
                let Some(id) = outcome.event else {
                    return Ok(Some(0));
                };
                let role = self.snapshot_in(c, w)?.head.role;
                let row = w.exact_history_point(c, id)?
                    .ok_or(Error::Integrity("request source/projection"))?;
                if row.role != role || row.request != request {
                    return Err(Error::Integrity("request owner binding"));
                }
                let receipt = w.runtime_receipt_at_position(c, role, row.ordinal)?;
                let debt = w.get(Key::ordinal(c, Namespace::Undelivered, row.ordinal)?)?;
                if receipt.is_some() == debt.is_some() {
                    return Err(Error::Integrity("request receipt/debt correspondence"));
                }
                Ok(Some(if receipt.is_some() { 2 } else { 1 }))
            })
        })
    }
    pub fn queue(&mut self, c: u8, first: u64, limit: usize) -> Result<Vec<RuntimeQueueItem>> {
        read_work!(self, w, {
            let raw = w.range_entries(Key::ordinal(c, Namespace::Queue, first)?, limit)?;
            let mut out = Vec::with_capacity(raw.len());
            for (key, raw) in raw {
                let sequence = key.ordinal_value()?;
                let (handle, body) = credits::history_ticket(&raw, 1)?;
                if handle[16..] != [0; 16] {
                    return Err(Error::Integrity("queue request handle"));
                }
                let request = handle[..16]
                    .try_into()
                    .map_err(|_| Error::Integrity("queue request"))?;
                w.tree.clear_read_proofs();
                let (record, typed) = w
                    .runtime_request(c, request)?
                    .ok_or(Error::Integrity("queue request missing"))?;
                if record.queue_sequence != sequence
                    || record.event.is_some()
                    || typed.as_bytes() != body
                {
                    return Err(Error::Integrity("queue request correspondence"));
                }
                out.push(RuntimeQueueItem {
                    sequence,
                    request,
                    body: typed,
                });
            }
            Ok(out)
        })
    }
    pub fn frontiers(&mut self, c: u8) -> Result<RuntimeFrontiers> {
        read_work!(self, w, {
            let (next, tails) = w.runtime_frontiers(c)?;
            Ok(RuntimeFrontiers { next, tails })
        })
    }
    pub fn source(&mut self, c: u8, role: u8, n: u64) -> Result<Option<RuntimeSource>> {
        read_work!(self, w, { w.direct_source(c, role, n) })
    }
    pub fn source_page(
        &mut self,
        c: u8,
        role: u8,
        first: u64,
        limit: usize,
    ) -> Result<Vec<RuntimeSource>> {
        if !(1..=32).contains(&limit) {
            return Err(Error::Bound("source page"));
        }
        let frontiers = self.frontiers(c)?;
        if role > 1 {
            return Err(Error::Bound("source role"));
        }
        let end = first
            .saturating_add(limit as u64)
            .min(frontiers.next[usize::from(role)]);
        let mut out = Vec::with_capacity(limit);
        for n in first..end {
            out.push(
                self.source(c, role, n)?
                    .ok_or(Error::Integrity("source page hole"))?,
            );
        }
        Ok(out)
    }
    pub fn debt_page(&mut self, c: u8, first: u64, limit: usize) -> Result<Vec<RuntimeSource>> {
        if !(1..=32).contains(&limit) {
            return Err(Error::Bound("debt page"));
        }
        // A debt ticket and its exact original must describe the same view.
        read_work!(self, w, {
            let role = self.snapshot_in(c, &mut w)?.head.role;
            let position = w.runtime_position(c, role, first)?;
            let base = position.checked_sub(first).ok_or(Error::Integrity("runtime debt position"))?;
            let entries = w.range_entries(Key::ordinal(c, Namespace::Undelivered, position)?, limit)?;
            let mut out = Vec::with_capacity(entries.len());
            for (key, raw) in entries {
                w.tree.clear_read_proofs();
                let n = key.ordinal_value()?.checked_sub(base).ok_or(Error::Integrity("runtime debt ordinal"))?;
                let (id, _) = credits::history_ticket(&raw, 3)?;
                let source = w.direct_source(c, role, n)?
                    .ok_or(Error::Integrity("debt source missing"))?;
                if source.id != id {
                    return Err(Error::Integrity("debt source correspondence"));
                }
                out.push(source);
            }
            Ok(out)
        })
    }

    /// The first eligible pending record and the peer frontier are proved
    /// together. A gap does not authorize consuming a later record.
    pub fn next_pending(&mut self, c: u8) -> Result<Option<(u64, PendingView)>> {
        read_work!(self, w, {
            let role = 1 - self.snapshot_in(c, &mut w)?.head.role;
            let (frontiers, _) = w.runtime_frontiers(c)?;
            let first = frontiers[usize::from(role)];
            Ok(w.direct_pending(c, role, first)?.map(|row| (first, row)))
        })
    }
    pub fn pending(&mut self, c: u8, n: u64) -> Result<Option<PendingView>> {
        read_work!(self, w, {
            let role = 1 - self.snapshot_in(c, &mut w)?.head.role;
            w.direct_pending(c, role, n)
        })
    }
    pub fn authority(&mut self, c: u8, id: Id) -> Result<Vec<u8>> {
        let raw = self
            .store
            .get(Key::hash(c, Namespace::Auth, id)?)?
            .ok_or(Error::Integrity("authority missing"))?;
        if self.store.crypto.checked_history_auth.parse(&raw)?.id != id {
            return Err(Error::Integrity("authority reference"));
        }
        Ok(raw)
    }
    pub fn receipts(&mut self, c: u8, first: u64, limit: usize) -> Result<Vec<RuntimeReceipt>> {
        if first == 0 || !(1..=32).contains(&limit) {
            return Err(Error::Bound("receipt page"));
        }
        read_work!(self, w, {
            let role = 1 - self.snapshot_in(c, &mut w)?.head.role;
            let (next, _) = w.runtime_frontiers(c)?;
            let mut out = Vec::with_capacity(limit);
            for n in first
                ..first
                    .saturating_add(limit as u64)
                    .min(next[usize::from(role)])
            {
                let raw = w
                    .runtime_receipt(c, role, n)?
                    .ok_or(Error::Integrity("readable receipt missing"))?;
                let id = history_types::hash_parts(b"kg:od2:receipt-id\0", &[&raw]);
                out.push(RuntimeReceipt {
                    ordinal: n,
                    id,
                    raw,
                });
            }
            Ok(out)
        })
    }
    /// Read the exact wire source and prior receipt against one proof of the
    /// active epoch, history tails, ordinal, parent edges and author evidence.
    pub fn acknowledge_input(&mut self, c: u8, role: u8, n: u64) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
        read_work!(self, w, { w.acknowledge_input(c, role, n) })
    }

    pub fn receipt(&mut self, c: u8, role: u8, n: u64) -> Result<Option<Vec<u8>>> {
        read_work!(self, w, { w.runtime_receipt(c, role, n) })
    }
    pub fn history(
        &mut self,
        c: u8,
        supplied: Option<&HistoryCursor>,
        limit: usize,
    ) -> Result<HistoryPage> {
        self.store
            .history_read_bounded(c, supplied, limit, Some(48 * 1024 - 512))
    }
    pub fn history_position(
        &self,
        c: u8,
        completed: Option<&HistoryCursor>,
    ) -> Result<HistoryPosition> {
        self.store.history_position(c, completed)
    }
    pub fn history_start(&self, c: u8) -> Result<HistoryPosition> {
        self.store.history_start(c)
    }
    pub fn projection_generation(&self) -> u64 {
        self.store.projection_generation
    }
    pub fn history_file(&mut self, c: u8, event: Id) -> Result<Option<HistoryAttachment>> {
        read_work!(self, w, { w.history_file(c, event) })
    }

    pub fn history_has_parent(&mut self, c: u8, event: Id) -> Result<bool> {
        read_work!(self, w, { w.history_has_parent(c, event) })
    }

    /// Check both causal parents against one authenticated view.
    pub fn history_has_parents(&mut self, c: u8, events: &[Id]) -> Result<bool> {
        if events.len() > 2 {
            return Err(Error::Bound("direct parents"));
        }
        read_work!(self, w, {
            w.with_checked_links(|w| {
                for id in events {
                    if !w.history_has_parent(c, *id)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            })
        })
    }

    pub fn history_point(&mut self, c: u8, event: Id) -> Result<Option<HistoryRow>> {
        self.store.history_point(c, event)
    }
}

impl<
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
> Work<'_, N, V>
{
    fn direct_source(&mut self, c: u8, role: u8, n: u64) -> Result<Option<RuntimeSource>> {
        let position = self.runtime_position(c, role, n)?;
        if self.get_metadata(history::lane(c, role, position)?)?.is_none() {
            return Ok(None);
        }
        let (e, raw) = self.runtime_event(c, role, n)?;
        Ok(Some(RuntimeSource {
            id: e.id,
            role,
            ordinal: n,
            raw,
        }))
    }

    fn direct_pending(&mut self, c: u8, role: u8, n: u64) -> Result<Option<PendingView>> {
        let position = self.runtime_position(c, role, n)?;
        let Some(raw) = self.get(Key::ordinal(c, Namespace::Pending, position)?)? else {
            return Ok(None);
        };
        let pending = credits::pending_view(&raw)?;
        self.history2_check_retry(
            c,
            &HistoryProtocol2Operation::AcceptPending {
                source: pending.body.clone(),
                head: pending.head,
                grant: None,
                admission_author_ref: pending
                    .admission_auth
                    .ok_or(Error::Integrity("pending admission"))?,
                auth: vec![],
            },
        )?;
        Ok(Some(pending))
    }
}
