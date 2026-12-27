//! Experimental Direct owner for a single already paired, immutable generation.
//! No production profiles or discovery. The caller owns a trusted key store,
//! authenticates the pairing and schedules the next nonempty deadline.
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use kilogram_identity::{DeviceId, DeviceIdentity};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use vodozemac::olm::{OlmMessage, Session};
use zeroize::Zeroizing;

#[cfg(all(windows, feature = "direct"))]
pub mod direct;
mod profile;
mod ranges;
pub mod storage;
pub use profile::{ProfileCommands, Ready};
pub use ranges::RangeReceipt;
pub use storage::{Card, CommitError};
use storage::{Change, DialogStore, Messages, Outbound, Prefix};

#[cfg(feature = "experimental-store")]
pub mod experimental;
#[cfg(feature = "sqlcipher")]
pub mod sqlcipher;
type SendPlan = (Vec<Id>, Option<(Vec<Outbound>, Session)>);

pub type Id = [u8; 32];
pub type Request = [u8; 16];
pub const AGE: Duration = Duration::from_secs(300);
const MAX_ITEMS: usize = 256;
const MAX_BYTES: usize = 64 * 1024;
const MAX_READY: usize = 16;
const MAX_TEXT: usize = 32 * 1024;
const EVENT: &str = "kilogram.experimental.direct.1.text";
const STORED: &str = "kilogram.experimental.direct.1.stored";

fn decode<T: DeserializeOwned>(data: &[u8]) -> Result<T> {
    let (value, rest) = postcard::take_from_bytes(data)?;
    ensure!(rest.is_empty(), "trailing bytes");
    Ok(value)
}

fn digest<T: Serialize>(value: &T) -> Result<Id> {
    Ok(*blake3::hash(&postcard::to_allocvec(value)?).as_bytes())
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub number: u64,
    pub request: Request,
    pub previous: Option<Id>,
    pub text: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Original {
    pub row: Row,
    pub signature: Vec<u8>,
}

impl Original {
    fn unsigned(scope: Id, sender: DeviceId, row: &Row) -> Result<Id> {
        digest(&(EVENT, scope, sender, row))
    }

    fn verify(&self, scope: Id, sender: DeviceId) -> Result<()> {
        ensure!(
            !self.row.text.is_empty() && self.row.text.len() <= MAX_TEXT,
            "text length"
        );
        sender.verify(&Self::unsigned(scope, sender, &self.row)?, &self.signature)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Eq, PartialEq)]
pub struct Envelope {
    number: u64,
    kind: u8,
    bytes: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize, Debug, Eq, PartialEq)]
pub struct Receipt {
    pub number: u64,
    pub event: Id,
    pub envelope: Id,
    range: Option<ranges::Bounds>,
    signature: Vec<u8>,
}

impl Receipt {
    pub fn id(&self) -> Result<Id> {
        digest(self)
    }

    fn statement(&self, scope: Id, receiver: DeviceId) -> Result<Id> {
        digest(&(
            STORED,
            scope,
            receiver,
            self.number,
            self.event,
            self.envelope,
        ))
    }

    fn check(&self, scope: Id, receiver: DeviceId, row: &Record) -> Result<()> {
        ensure!(
            self.range.is_none()
                && self.event == row.event
                && self.envelope == row.wire
                && self.number == row.original.row.number,
            "receipt does not match"
        );
        receiver.verify(&self.statement(scope, receiver)?, &self.signature)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, Eq, PartialEq)]
pub struct Frontier {
    pub number: u64,
    pub event: Option<Id>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Incoming {
    pub original: Original,
    pub wire: Id,
}

#[derive(Clone)]
pub struct Record {
    pub original: Original,
    pub event: Id,
    pub wire: Id,
}

impl Record {
    pub fn new(original: Original, wire: Id) -> Result<Self> {
        Ok(Self {
            event: digest(&original)?,
            original,
            wire,
        })
    }
}

#[derive(Clone)]
pub enum Delivery {
    Waiting(Envelope),
    Done(Receipt),
}

fn index(n: u64) -> Result<usize> {
    Ok(usize::try_from(n.checked_sub(1).context("zero ordinal")?)?)
}

pub struct Profile {
    pub signer: DeviceIdentity,
    pub peer: DeviceId,
    pub storage_key: Zeroizing<Id>,
}

impl Profile {
    pub fn scope(&self, session: &Session) -> Result<Id> {
        Self::generation(self.signer.device_id(), self.peer, session)
    }

    fn generation(local: DeviceId, peer: DeviceId, session: &Session) -> Result<Id> {
        let mut pair = [local, peer];
        ensure!(pair[0] != pair[1], "self connection");
        pair.sort();
        digest(&("kilogram.experimental.direct.1", pair, session.session_id()))
    }
}

pub struct Dialog<D: DialogStore> {
    storage: D,
    revision: D::Revision,
    blocked: bool,
    profile: Profile,
    scope: Id,
    session: Session,
    pending: Vec<Incoming>,
    pending_bytes: usize,
    due: Option<Instant>,
}

impl<D: DialogStore> Dialog<D> {
    fn new(profile: Profile, scope: Id, storage: D, session: Session) -> Self {
        Self {
            revision: storage.revision(),
            storage,
            blocked: false,
            profile,
            scope,
            session,
            pending: vec![],
            pending_bytes: 0,
            due: None,
        }
    }

    fn ready(&self) -> Result<()> {
        ensure!(!self.blocked, "unknown outcome, reopen required");
        self.storage.check()?;
        ensure!(
            self.revision == self.storage.revision(),
            CommitError::Conflict
        );
        Ok(())
    }

    pub fn scope(&self) -> Id {
        self.scope
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }
    pub fn debt(&self) -> Result<usize> {
        self.ready()?;
        Ok(self.storage.prefix().outstanding)
    }

    pub fn publish_card(&mut self) -> Result<()> {
        self.ready()?;
        self.storage.publish_card(None)
    }

    pub fn mark_read(&mut self, through: Frontier) -> Result<()> {
        ensure!(through == self.frontier()?, "stale read boundary");
        self.storage.publish_card(Some(through.number))
    }

    pub fn shutdown(&mut self) -> Result<()> {
        self.flush()?;
        self.storage.close()?;
        self.publish_card()
    }

    pub fn lookup(&self, request: Request) -> Result<Option<(u64, Id)>> {
        self.ready()?;
        self.storage.request(request)
    }

    fn record(&self, sent: bool, number: u64) -> Result<Record> {
        self.ready()?;
        ensure!(number > 0, "zero ordinal");
        self.storage.record(sent, number)
    }
    pub fn row(&self, outgoing: bool, number: u64) -> Result<(Row, Id)> {
        let r = self.record(outgoing, number)?;
        ensure!(!r.original.row.text.is_empty(), "locally deleted");
        Ok((r.original.row, r.event))
    }

    /// Remove one local body. An outstanding delivery remains an outstanding
    /// delivery, and duplicate wire messages cannot recreate the body.
    pub fn delete_local(&mut self, outgoing: bool, number: u64, event: Id) -> Result<bool> {
        self.ready()?;
        let row = self.record(outgoing, number)?;
        ensure!(row.event == event, "wrong deletion target");
        if row.original.row.text.is_empty() {
            return Ok(false);
        }
        self.write(Change::Delete {
            outgoing,
            number,
            event,
        })?;
        Ok(true)
    }

    /// Durable rows in one direction, in ascending order. Pass None for
    /// the newest page or its oldest ordinal as the next exclusive cursor.
    pub fn history_before(
        &self,
        outgoing: bool,
        before: Option<u64>,
        limit: usize,
    ) -> Result<Vec<(Row, Id)>> {
        self.ready()?;
        ensure!((1..=MAX_ITEMS).contains(&limit), "invalid page size");
        let select = |p: Prefix| {
            if outgoing {
                p.sent.number
            } else {
                p.received.number
            }
        };
        let last = select(self.storage.prefix());
        let mut n = match before {
            Some(cursor) => {
                let prev = cursor.checked_sub(1).context("zero history cursor")?;
                ensure!(prev <= last, "future history cursor");
                prev
            }
            None => last,
        };
        let mut page = Vec::with_capacity(limit);
        let mut budget = 256 * 1024;
        let mut rows = Vec::new();
        while n > 0 && page.len() < limit {
            let item = self.proof_record(outgoing, n, &mut rows)?;
            n -= 1;
            let row = item.original.row;
            if row.text.is_empty() {
                continue;
            }
            if row.text.len() > budget {
                break;
            }
            budget -= row.text.len();
            page.push((row, item.event));
            if budget == 0 {
                break;
            }
        }
        page.reverse();
        Ok(page)
    }

    /// Volatile preview only. Never a source of proofs or durable cursors.
    pub fn buffered(&self, number: u64) -> Result<Option<&Row>> {
        let saved = self.frontier()?.number;
        ensure!(number > 0, "zero ordinal");
        if number <= saved {
            return Ok(None);
        }
        Ok(self
            .pending
            .get(index(number - saved)?)
            .map(|d| &d.original.row))
    }

    pub fn send(&mut self, request: Request, text: String) -> Result<Id> {
        self.send_ready(vec![(request, text)])?
            .pop()
            .context("missing send result")
    }

    /// Atomically submit 1..=16 distinct ready requests, at most 64 KiB of text.
    /// No delay to fill the batch. Retry an uncertain result with the same IDs.
    pub fn send_ready(&mut self, messages: Vec<(Request, String)>) -> Result<Vec<Id>> {
        let (results, plan) = self.plan_send(messages)?;
        if let Some((send, trial)) = plan {
            self.commit(send, trial)?;
        }
        Ok(results)
    }

    fn plan_send(&self, messages: Vec<(Request, String)>) -> Result<SendPlan> {
        self.ready()?;
        ensure!(
            (1..=MAX_READY).contains(&messages.len()),
            "invalid send batch"
        );
        let mut results = Vec::with_capacity(messages.len());
        let mut seen = BTreeSet::new();
        let mut size = 0;
        let mut fresh = Vec::new();
        for (request, text) in messages {
            ensure!(seen.insert(request), "repeated request in batch");
            ensure!(!text.is_empty() && text.len() <= MAX_TEXT, "text length");
            size += text.len();
            ensure!(size <= MAX_BYTES, "send batch too large");
            if let Some((n, event)) = self.lookup(request)? {
                ensure!(self.row(true, n)?.0.text == text, CommitError::Conflict);
                results.push(event);
            } else {
                fresh.push((results.len(), request, text));
                results.push([0; 32]);
            }
        }
        if fresh.is_empty() {
            return Ok((results, None));
        }
        let mut trial = Session::from_pickle(self.session.pickle());
        let signer = &self.profile.signer;
        let mut prior = self.storage.prefix().sent;
        let mut outgoing = Vec::with_capacity(fresh.len());
        for (i, request, text) in fresh {
            let number = prior.number.checked_add(1).context("outgoing exhausted")?;
            let row = Row {
                number,
                request,
                previous: prior.event,
                text,
            };
            let signature = signer
                .sign(&Original::unsigned(self.scope, signer.device_id(), &row)?)
                .to_vec();
            let original = Original { row, signature };
            let plaintext = Zeroizing::new(postcard::to_allocvec(&original)?);
            let (kind, bytes) = trial.encrypt(&*plaintext)?.to_parts();
            let event = *blake3::hash(&plaintext).as_bytes();
            prior = Frontier {
                number,
                event: Some(event),
            };
            results[i] = event;
            ensure!(bytes.len() <= MAX_BYTES, "envelope size");
            outgoing.push(Outbound {
                original,
                envelope: Envelope {
                    number,
                    kind: kind.try_into()?,
                    bytes,
                },
            });
        }
        Ok((results, Some((outgoing, trial))))
    }

    fn delivery(&self, n: u64) -> Result<Delivery> {
        self.delivery_with(n, None)
    }

    fn delivery_with(&self, n: u64, loaded: Option<&Record>) -> Result<Delivery> {
        self.ready()?;
        ensure!(n != 0, "zero ordinal");
        self.storage.delivery(n, loaded)
    }
    pub fn envelope(&self, n: u64) -> Result<Option<Envelope>> {
        Ok(match self.delivery(n)? {
            Delivery::Waiting(wire) => Some(wire),
            Delivery::Done(_) => None,
        })
    }

    pub fn receive(&mut self, now: Instant, envelope: Envelope) -> Result<Id> {
        self.advance(now)?;
        ensure!(envelope.bytes.len() <= MAX_BYTES, "oversize envelope");
        let wire = digest(&envelope)?;
        let saved = self.storage.prefix().received;
        if envelope.number <= saved.number {
            let existing = self.record(false, envelope.number)?;
            ensure!(wire == existing.wire, "different envelope");
            return Ok(existing.event);
        }
        let pos = index(envelope.number - saved.number)?;
        if let Some(existing) = self.pending.get(pos) {
            ensure!(wire == existing.wire, "different pending envelope");
            return digest(&existing.original);
        }
        ensure!(pos == self.pending.len(), "gap");

        let msg = OlmMessage::from_parts(envelope.kind.into(), &envelope.bytes)?;
        let mut trial = Session::from_pickle(self.session.pickle());
        let plain = Zeroizing::new(trial.decrypt(&msg)?);
        let original: Original = decode(&plain)?;
        original.verify(self.scope, self.profile.peer)?;
        let previous = match self.pending.last() {
            Some(data) => Some(digest(&data.original)?),
            None => saved.event,
        };
        ensure!(
            original.row.number == envelope.number && original.row.previous == previous,
            "wrong predecessor"
        );
        let event = digest(&original)?;
        let item = Incoming { original, wire };
        let size = postcard::to_allocvec(&item)?.len();
        ensure!(size <= MAX_BYTES, "oversize record");
        if self.pending_bytes + size > MAX_BYTES {
            self.flush()?;
        }
        if self.pending.is_empty() {
            self.due = Some(now + AGE);
        }
        self.session = trial;
        self.pending.push(item);
        self.pending_bytes += size;
        if self.pending.len() == MAX_ITEMS || self.pending_bytes >= MAX_BYTES {
            self.flush()?;
        }
        Ok(event)
    }

    pub fn advance(&mut self, now: Instant) -> Result<()> {
        self.ready()?;
        if self.due.is_some_and(|due| now >= due) {
            self.flush()?;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        self.ready()?;
        if !self.pending.is_empty() {
            self.commit(Vec::new(), Session::from_pickle(self.session.pickle()))?;
        }
        Ok(())
    }

    fn write(&mut self, change: Change<'_>) -> Result<()> {
        let outcome = self.storage.commit(self.revision, change);
        self.resolve(outcome)
    }

    fn resolve(&mut self, outcome: storage::CommitResult) -> Result<()> {
        if matches!(outcome, Err(CommitError::Unknown(_))) {
            self.blocked = true;
        }
        outcome?;
        self.revision = self.storage.revision();
        Ok(())
    }

    fn commit(&mut self, outgoing: Vec<Outbound>, session: Session) -> Result<()> {
        let change = Change::Messages(Messages {
            received: &self.pending,
            sent: &outgoing,
            session: &session,
        });
        let outcome = self.storage.commit(self.revision, change);
        self.resolve(outcome)?;
        self.accept(session);
        Ok(())
    }

    fn accept(&mut self, session: Session) {
        self.revision = self.storage.revision();
        self.session = session;
        self.pending.clear();
        self.pending_bytes = 0;
        self.due = None;
    }

    fn page_size(&self) -> usize {
        #[cfg(test)]
        {
            self.storage.page_size()
        }
        #[cfg(not(test))]
        {
            MAX_ITEMS
        }
    }

    pub fn frontier(&self) -> Result<Frontier> {
        self.ready()?;
        Ok(self.storage.prefix().received)
    }

    /// Complete plan for a small outbox. Larger outboxes require paging.
    pub fn resume(&self, point: Frontier) -> Result<impl Iterator<Item = (u64, bool)> + use<D>> {
        ensure!(
            self.debt()? <= self.page_size(),
            "use resume_after for a large outbox"
        );
        Ok(self.resume_after(point, 0)?.into_iter())
    }

    /// Continue with the last returned ordinal. A full page can have a successor.
    pub fn resume_after(&self, point: Frontier, after: u64) -> Result<Vec<(u64, bool)>> {
        self.ready()?;
        let expected = if point.number == 0 {
            None
        } else {
            Some(self.record(true, point.number)?.event)
        };
        ensure!(
            point.event == expected && point.number >= self.storage.prefix().highest_proven,
            "unproven frontier"
        );
        let page = self.storage.pending_after(after, self.page_size())?;
        let mut previous = after;
        ensure!(page.len() <= self.page_size(), "outbox page overflow");
        for &n in &page {
            ensure!(
                n > previous && n <= self.storage.prefix().sent.number,
                "invalid outbox cursor"
            );
            previous = n;
        }
        Ok(page.into_iter().map(|n| (n, n <= point.number)).collect())
    }

    pub fn receipt(&self, number: u64) -> Result<Option<Receipt>> {
        if number > self.frontier()?.number {
            return Ok(None);
        }
        Ok(Some(self.sign_receipt(self.record(false, number)?)?))
    }

    // Reuse a bounded read for descending ordinals, including sparse ACKs.
    fn proof_record(&self, sent: bool, n: u64, rows: &mut Vec<Record>) -> Result<Record> {
        ensure!(n > 0, "zero receipt number");
        if rows.first().is_none_or(|r| r.original.row.number > n) {
            *rows = self.storage.ending_at(sent, n)?;
            ensure!(rows.len() <= MAX_ITEMS, "oversize read");
        }
        rows.truncate(rows.partition_point(|r| r.original.row.number <= n));
        let item = rows.pop().context("missing durable row")?;
        ensure!(item.original.row.number == n, "discontinuous page");
        Ok(item)
    }

    fn sign_receipt(&self, row: Record) -> Result<Receipt> {
        let number = row.original.row.number;
        let mut ack = Receipt {
            number,
            event: row.event,
            envelope: row.wire,
            range: None,
            signature: vec![],
        };
        let signer = &self.profile.signer;
        ack.signature = signer
            .sign(&ack.statement(self.scope, signer.device_id())?)
            .to_vec();
        Ok(ack)
    }

    /// One inclusive contiguous range of durable messages. Buffered text
    /// never authorizes a receipt, even if part of the range is durable.
    pub fn receipts(&self, first: u64, last: u64) -> Result<Vec<Receipt>> {
        ensure!(
            first > 0
                && first <= last
                && last - first < MAX_ITEMS as u64
                && last <= self.frontier()?.number,
            "invalid receipt range"
        );
        let mut block = Vec::new();
        let mut results = Vec::with_capacity((last - first + 1) as usize);
        for n in (first..=last).rev() {
            results.push(self.sign_receipt(self.proof_record(false, n, &mut block)?)?);
        }
        results.reverse();
        Ok(results)
    }

    pub fn acknowledge(&mut self, ack: Receipt) -> Result<()> {
        self.acknowledge_batch(std::slice::from_ref(&ack))
    }

    /// Check every proof before making any change. Retries can overlap
    /// older groups. Commit only previously outstanding numbers, once.
    pub fn acknowledge_batch(&mut self, proofs: &[Receipt]) -> Result<()> {
        self.ready()?;
        ensure!(
            (1..=MAX_ITEMS).contains(&proofs.len()),
            "invalid receipt batch"
        );
        let mut unique = std::collections::BTreeMap::<u64, &Receipt>::new();
        let mut fresh = Vec::with_capacity(proofs.len());
        for ack in proofs {
            if let Some(other) = unique.insert(ack.number, ack) {
                ensure!(other == ack, "conflicting repeated proof");
            }
        }
        let mut block = Vec::new();
        for ack in unique.into_values().rev() {
            let row = self.proof_record(true, ack.number, &mut block)?;
            if let Delivery::Done(prior) = self.delivery_with(ack.number, Some(&row))? {
                if prior.range.is_some() {
                    ack.check(self.scope, self.profile.peer, &row)?;
                } else {
                    ensure!(&prior == ack, "different proof");
                }
                continue;
            }
            ack.check(self.scope, self.profile.peer, &row)?;
            fresh.push(ack.clone());
        }
        if fresh.is_empty() {
            return Ok(());
        }
        self.write(Change::Receipts(fresh))
    }

    pub fn committed(&self, number: u64) -> Result<Option<Receipt>> {
        Ok(match self.delivery(number)? {
            Delivery::Waiting(_) => None,
            Delivery::Done(r) => Some(r),
        })
    }
}

#[cfg(all(test, feature = "experimental-store"))]
mod tests;
#[cfg(all(test, feature = "sqlcipher", not(feature = "experimental-store")))]
mod tests {
    mod contract;
    pub(crate) use contract::sessions;
}
