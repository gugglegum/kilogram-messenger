//! Experimental Direct owner for a single already paired, immutable generation.
//! No production profiles or discovery. The caller owns a trusted key store,
//! authenticates the pairing and schedules the next nonempty deadline.
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use kilogram_identity::{DeviceId, DeviceIdentity};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use vodozemac::olm::{OlmMessage, Session};
use zeroize::Zeroizing;

mod archive;
#[cfg(feature = "redb-control")]
mod catalog;
#[cfg(not(feature = "redb-control"))]
#[path = "native_catalog.rs"]
mod catalog;
pub use catalog::{Card, Cards, Catalog, Ready};
type SendPlan = (Vec<Id>, Option<(Vec<Outgoing>, Session)>);
mod maintenance;
mod ranges;
pub use ranges::RangeReceipt;
mod store;
mod store_io;
pub use archive::{Collection, Reads};
pub use maintenance::{Maintenance, QUIET};
pub use store::{Engine, JournalCost, Opening, Stats};
pub use store_io::{WriteMeter, Writes};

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
struct Original {
    row: Row,
    signature: Vec<u8>,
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

#[derive(Serialize, Deserialize)]
struct Incoming {
    original: Original,
    wire: Id,
}

// Position and link come from the preceding authenticated row or
// from the block header. Signatures and wire digests stay byte exact.
#[derive(Clone, Serialize, Deserialize)]
struct StoredIncoming {
    request: Request,
    text: String,
    signature: Vec<u8>,
    wire: Id,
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
    fn expand(self, number: u64, previous: Option<Id>) -> Result<Incoming> {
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
const WIRE_WINDOW: usize = 160;

#[derive(Clone, Serialize, Deserialize)]
struct Outgoing {
    request: Request,
    text: String,
    signature: Vec<u8>,
    kind: u8,
    copied: u8,
    bytes: Vec<u8>,
}

// Only a commit changing the ratchet carries a session. No per-message
// intermediate session snapshots in a batch of incoming messages.
#[derive(Serialize, Deserialize)]
enum Batch {
    Start(Vec<u8>),
    Change {
        incoming: Vec<StoredIncoming>,
        outgoing: Vec<Outgoing>,
        session: store::SnapshotEdit,
    },
    Acks(Vec<SavedProof>),
    Range(ranges::Applied),
    #[cfg(not(feature = "redb-control"))]
    Linked(archive::Linked),
}

// For an original that must precede the proof in every possible replay,
// both IDs are already authenticated by the preceding journal frame.
// Keep the full receipt for older rows so startup never reads the archive.
#[derive(Serialize, Deserialize)]
enum SavedProof {
    Hot { number: u64, signature: Vec<u8> },
    Full(Receipt),
}

impl SavedProof {
    fn apply(self, history: &mut History) -> Result<()> {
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
struct Record {
    original: Original,
    event: Id,
    wire: Id,
}

impl Record {
    fn new(original: Original, wire: Id) -> Result<Self> {
        Ok(Self {
            event: digest(&original)?,
            original,
            wire,
        })
    }
}

#[derive(Clone)]
struct Sent {
    record: Record,
    delivery: Delivery,
}

#[derive(Clone)]
enum Delivery {
    Waiting(Envelope),
    Done(Receipt),
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
struct Prefix {
    sent: Frontier,
    received: Frontier,
    highest_proven: u64,
    outstanding: usize,
}

#[derive(Clone, Default)]
struct History {
    #[cfg(not(feature = "redb-control"))]
    blocks: Vec<archive::Hot>,
    base: Prefix,
    wire_window: Vec<u8>,
    sent: Vec<Sent>,
    received: Vec<Record>,
    requests: HashMap<Request, usize>,
    highest_proven: u64,
    outstanding: BTreeSet<u64>,
    // Authenticated, already accepted ACKs for envelopes in the archive.
    late: HashMap<u64, Receipt>,
}

fn index(n: u64) -> Result<usize> {
    Ok(usize::try_from(n.checked_sub(1).context("zero ordinal")?)?)
}

impl History {
    fn linked_bytes(&self) -> u64 {
        #[cfg(feature = "redb-control")]
        {
            0
        }
        #[cfg(not(feature = "redb-control"))]
        {
            self.blocks.iter().map(archive::Hot::size).sum()
        }
    }

    fn reset(&mut self, base: Prefix) {
        *self = Self {
            base,
            highest_proven: base.highest_proven,
            ..Self::default()
        };
    }

    // The suffix can include both new sends and ACKs for the frozen prefix.
    // Reindex only live hot records, without decrypting the suffix again.
    fn rebase(&mut self, base: Prefix, late: HashMap<u64, Receipt>) -> Result<()> {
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

    fn prefix(&self) -> Prefix {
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

    fn hot_sent(&self, n: u64) -> Result<&Sent> {
        self.sent
            .get(index(
                n.checked_sub(self.base.sent.number).context("archived")?,
            )?)
            .context("unknown outgoing")
    }

    fn insert_sent(&mut self, data: Outgoing) -> Result<()> {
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

    fn insert_received(&mut self, data: Incoming) -> Result<()> {
        let prior = self.prefix().received;
        ensure!(
            prior.number.checked_add(1) == Some(data.original.row.number)
                && data.original.row.previous == prior.event,
            "inconsistent incoming"
        );
        self.received.push(Record::new(data.original, data.wire)?);
        Ok(())
    }

    fn finish(&mut self, ack: Receipt) -> Result<()> {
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

pub struct Profile {
    pub signer: DeviceIdentity,
    pub peer: DeviceId,
    pub storage_key: Zeroizing<Id>,
}

impl Profile {
    pub fn scope(&self, session: &Session) -> Result<Id> {
        let mut pair = [self.signer.device_id(), self.peer];
        ensure!(pair[0] != pair[1], "self connection");
        pair.sort();
        digest(&("kilogram.experimental.direct.1", pair, session.session_id()))
    }

    fn chain(&self, scope: Id) -> Result<Id> {
        digest(&(
            "kilogram.experimental.log.1",
            self.signer.device_id(),
            self.peer,
            scope,
        ))
    }
}

/// A read-only view of a clean segmented conversation, without enabling
/// the network or starting a writer. Drop before acquiring a writable owner.
/// After an unclean shutdown redb may require writable recovery first.
pub struct Timeline(Owner);

impl Timeline {
    pub fn open(path: &Path, profile: Profile, scope: Id) -> Result<Self> {
        Ok(Self(Owner::restore(
            path,
            Engine::Segmented,
            profile,
            scope,
            store::Access::Browse,
            None,
        )?))
    }

    pub fn history_before(
        &self,
        outgoing: bool,
        before: Option<u64>,
        limit: usize,
    ) -> Result<Vec<(Row, Id)>> {
        self.0.history_before(outgoing, before, limit)
    }

    pub fn archive_reads(&self) -> Reads {
        self.0.archive_reads()
    }

    pub fn cache(&self) -> Option<(u64, usize)> {
        self.0.store.preview_cache()
    }
}

pub struct Owner {
    registration: Option<catalog::Registration>,
    pub(crate) store: store::Store,
    profile: Profile,
    scope: Id,
    session: Session,
    history: History,
    pending: Vec<Incoming>,
    pending_bytes: usize,
    due: Option<Instant>,
}

impl Owner {
    pub fn create(path: &Path, engine: Engine, profile: Profile, session: Session) -> Result<Self> {
        Self::create_in(path, engine, profile, session, None)
    }

    fn create_in(
        path: &Path,
        engine: Engine,
        profile: Profile,
        session: Session,
        shared: Option<store::ProfileDb>,
    ) -> Result<Self> {
        let scope = profile.scope(&session)?;
        let mut history = History::default();
        let mut store = store::Store::open(
            path,
            engine,
            &profile.storage_key,
            profile.chain(scope)?,
            store::Access::Create,
            &mut history,
            shared,
        )?;
        let mut initial = store::Store::snapshot(&session)?;
        store.append(&Batch::Start(std::mem::take(&mut *initial)))?;
        Ok(Self::new(profile, scope, store, history, session))
    }

    pub fn open(path: &Path, engine: Engine, profile: Profile, scope: Id) -> Result<Self> {
        Self::restore(path, engine, profile, scope, store::Access::Resume, None)
    }

    fn restore(
        path: &Path,
        engine: Engine,
        profile: Profile,
        scope: Id,
        access: store::Access,
        shared: Option<store::ProfileDb>,
    ) -> Result<Self> {
        let mut history = History::default();
        let store = store::Store::open(
            path,
            engine,
            &profile.storage_key,
            profile.chain(scope)?,
            access,
            &mut history,
            shared,
        )?;
        let session = store.restore_session()?;
        ensure!(profile.scope(&session)? == scope, "wrong generation");
        Ok(Self::new(profile, scope, store, history, session))
    }

    fn new(
        profile: Profile,
        scope: Id,
        store: store::Store,
        history: History,
        session: Session,
    ) -> Self {
        Self {
            registration: None,
            profile,
            scope,
            store,
            history,
            session,
            pending: vec![],
            pending_bytes: 0,
            due: None,
        }
    }

    fn ready(&self) -> Result<()> {
        ensure!(!self.store.uncertain, "unknown outcome, reopen required");
        Ok(())
    }

    pub fn scope(&self) -> Id {
        self.scope
    }
    pub fn stats(&self) -> Stats {
        self.store.stats()
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }
    pub fn debt(&self) -> Result<usize> {
        self.ready()?;
        Ok(self.history.prefix().outstanding)
    }

    /// In a shared profile the first counter includes the catalog and all
    /// conversation metadata, once. Sidecar counters are per conversation.
    pub fn write_meter(&self) -> Result<WriteMeter> {
        Ok(WriteMeter {
            db: self.store.counts.clone(),
            archive: self
                .store
                .archive
                .as_ref()
                .context("requires segmented profile")?
                .counts(),
            journal: self.store.journal_counts.clone(),
            spool: self
                .store
                .archive
                .as_ref()
                .context("missing archive")?
                .outbox_counts(),
            catalog: self
                .registration
                .as_ref()
                .map(catalog::Registration::counts)
                .filter(|counts| !std::sync::Arc::ptr_eq(counts, &self.store.counts)),
        })
    }

    /// Optional explicit fold for accounting and maintenance. Confirmation
    /// does not wait for this step: journal commits are already durable.
    pub fn consolidate_profile(&self) -> Result<()> {
        self.ready()?;
        self.store.consolidate()
    }

    pub fn opening(&self) -> Opening {
        self.store.opening
    }
    pub fn generation(&self) -> u64 {
        self.store.generation()
    }
    pub fn tail(&self) -> Stats {
        self.store.tail()
    }
    pub fn archive_reads(&self) -> Reads {
        self.store
            .archive
            .as_ref()
            .map(archive::Archive::reads)
            .unwrap_or_default()
    }

    /// Compact only the durable prefix. Does not publish volatile incoming data.
    pub fn checkpoint(&mut self) -> Result<()> {
        self.store.checkpoint(&mut self.history)
    }

    /// Start a single preparation. A false result means empty or already busy.
    pub fn begin_checkpoint(&mut self) -> Result<bool> {
        self.store.begin(&self.history)
    }

    pub fn checkpoint_pending(&self) -> bool {
        self.store.running()
    }

    /// Join and atomically install only the frozen prefix, leaving newer changes hot.
    pub fn finish_checkpoint(&mut self) -> Result<bool> {
        self.store.finish(&mut self.history)
    }

    pub fn journal_cost(&self) -> JournalCost {
        self.store.journal_cost
    }

    pub fn last_collection(&self) -> Collection {
        self.store.collection
    }

    /// Explicit idle-only reclamation of database file space. Returns bytes
    /// written by the database backend, excluding filesystem metadata.
    pub fn compact_metadata(&mut self) -> Result<u64> {
        ensure!(self.pending.is_empty(), "flush pending messages first");
        #[cfg(feature = "redb-control")]
        {
            self.store.compact()
        }
        #[cfg(not(feature = "redb-control"))]
        {
            self.store.compact_native(&mut self.history)
        }
    }

    fn archive(&self) -> Result<archive::View<'_>> {
        self.store.view()
    }

    pub fn lookup(&self, request: Request) -> Result<Option<(u64, Id)>> {
        self.ready()?;
        if let Some(&i) = self.history.requests.get(&request) {
            let record = &self.history.sent[i].record;
            return Ok(Some((record.original.row.number, record.event)));
        }
        if self.history.base.sent.number != 0
            && let Some(n) = self.archive()?.request(request)?
        {
            let row = self.record(true, n)?;
            ensure!(row.original.row.request == request, "wrong request binding");
            return Ok(Some((n, row.event)));
        }
        Ok(None)
    }

    fn record(&self, sent: bool, number: u64) -> Result<Record> {
        self.ready()?;
        ensure!(number != 0, "zero ordinal");
        let base = self.history.base;
        if number
            <= if sent {
                base.sent.number
            } else {
                base.received.number
            }
        {
            return self.archive()?.record(sent, number);
        }
        if sent {
            Ok(self.history.hot_sent(number)?.record.clone())
        } else {
            self.history
                .received
                .get(index(number - base.received.number)?)
                .cloned()
                .context("not durable")
        }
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
        ensure!(self.store.archive.is_some(), "segmented layout required");
        let row = self.record(outgoing, number)?;
        ensure!(row.event == event, "wrong deletion target");
        if row.original.row.text.is_empty() {
            return Ok(false);
        }
        self.finish_checkpoint()?;
        // A linked hot block becomes an ordinary cold block before its
        // first rewrite. A failed edit cannot unpublish the old message.
        #[cfg(not(feature = "redb-control"))]
        if self.history.covered(outgoing) >= number && !self.history.blocks.is_empty() {
            self.checkpoint()?;
        }
        let edit = archive::Deletion {
            sent: outgoing,
            number,
            event,
        };
        ensure!(
            self.store.begin_edit(&self.history, Some(edit))?,
            "archive busy"
        );
        self.finish_checkpoint()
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
        let archived = select(self.history.base);
        let last = select(self.history.prefix());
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
        // Consume a whole block backwards before following the preceding
        // ordinal. Do not fetch a second block when the caller's page is full.
        let mut block = Vec::new();
        while n > 0 && page.len() < limit {
            let entry = if n > archived {
                self.row(outgoing, n)?
            } else {
                if block.is_empty() {
                    block = self.archive()?.block(outgoing, n)?;
                    block.truncate(block.partition_point(|r| r.number() <= n));
                }
                let item = block.pop().context("missing archived row")?;
                ensure!(item.number() == n, "discontinuous page");
                let archive::Archived::Live(item) = item else {
                    n -= 1;
                    continue;
                };
                (item.original.row, item.event)
            };
            if entry.0.text.len() > budget {
                break;
            }
            budget -= entry.0.text.len();
            page.push(entry);
            n -= 1;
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
                ensure!(self.row(true, n)?.0.text == text, "request conflict");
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
        let mut prior = self.history.prefix().sent;
        let mut outgoing = Vec::with_capacity(fresh.len());
        let mut window = self.history.wire_window.clone();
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
            let copied = window
                .iter()
                .zip(&bytes)
                .take_while(|(a, b)| a == b)
                .count();
            window.clear();
            window.extend_from_slice(&bytes[..bytes.len().min(WIRE_WINDOW)]);
            outgoing.push(Outgoing {
                copied: u8::try_from(copied)?,
                request,
                text: original.row.text,
                signature: original.signature,
                kind: kind.try_into()?,
                bytes: bytes[copied..].to_vec(),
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
        if let Some(ack) = self.history.late.get(&n) {
            return Ok(Delivery::Done(ack.clone()));
        }
        if n <= self.history.base.sent.number {
            return self.archive()?.delivery(n, loaded);
        }
        Ok(self.history.hot_sent(n)?.delivery.clone())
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
        let saved = self.history.prefix().received;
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

    fn commit(&mut self, outgoing: Vec<Outgoing>, session: Session) -> Result<()> {
        self.store.rotate(&mut self.history, outgoing.len())?;
        self.invalidate_card()?;
        let mut batch = self.change_batch(outgoing, &session)?;
        #[cfg(feature = "redb-control")]
        self.store.append(&batch)?;
        #[cfg(not(feature = "redb-control"))]
        self.store.append_change(&mut self.history, &batch)?;
        self.store.uncertain = true;
        self.apply_change(&mut batch)?;
        self.session = session;
        self.store.uncertain = false;
        Ok(())
    }

    fn change_batch(&self, outgoing: Vec<Outgoing>, session: &Session) -> Result<Batch> {
        let snapshot = self
            .store
            .snapshot_edit(&store::Store::snapshot(session)?)?;
        let batch = Batch::Change {
            incoming: self.pending.iter().map(StoredIncoming::from).collect(),
            outgoing,
            session: snapshot,
        };
        Ok(batch)
    }

    fn apply_change(&mut self, batch: &mut Batch) -> Result<()> {
        let Batch::Change { outgoing, .. } = batch else {
            unreachable!()
        };
        for data in self.pending.drain(..) {
            self.history.insert_received(data)?;
        }
        for data in outgoing.drain(..) {
            self.history.insert_sent(data)?;
        }
        self.pending_bytes = 0;
        self.due = None;
        Ok(())
    }

    pub fn frontier(&self) -> Result<Frontier> {
        self.ready()?;
        Ok(self.history.prefix().received)
    }

    /// Complete plan for a small outbox. Larger outboxes require paging.
    pub fn resume(&self, point: Frontier) -> Result<impl Iterator<Item = (u64, bool)> + use<>> {
        ensure!(
            self.debt()? <= self.store.outbox_limit(),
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
            point.event == expected && point.number >= self.history.highest_proven,
            "unproven frontier"
        );
        let mut page = Vec::new();
        let mut cursor = after;
        while cursor < self.history.base.sent.number
            && self.history.base.outstanding > self.history.late.len()
        {
            let Some(n) = self.archive()?.next_pending(cursor + 1)? else {
                break;
            };
            ensure!(
                n > cursor && n <= self.history.base.sent.number,
                "invalid outbox cursor"
            );
            cursor = n;
            if !self.history.late.contains_key(&n) {
                page.push((n, n <= point.number));
                if page.len() == self.store.outbox_limit() {
                    return Ok(page);
                }
            }
        }
        use std::ops::Bound::{Excluded, Unbounded};
        for &n in self
            .history
            .outstanding
            .range((Excluded(after), Unbounded))
            .take(self.store.outbox_limit() - page.len())
        {
            page.push((n, n <= point.number));
        }
        Ok(page)
    }

    pub fn receipt(&self, number: u64) -> Result<Option<Receipt>> {
        if number > self.frontier()?.number {
            return Ok(None);
        }
        Ok(Some(self.sign_receipt(self.record(false, number)?)?))
    }

    // Visit descending ordinals, decoding each immutable block at most once.
    // The local scratch cannot survive an edit, cut or change of scope.
    fn proof_record(
        &self,
        sent: bool,
        n: u64,
        block: &mut Vec<archive::Archived>,
    ) -> Result<Record> {
        let base = if sent {
            self.history.base.sent
        } else {
            self.history.base.received
        };
        ensure!(n > 0, "zero receipt number");
        if n > base.number {
            return self.record(sent, n);
        }
        if block.first().is_none_or(|item| item.number() > n) {
            *block = self.archive()?.block(sent, n)?;
        }
        block.truncate(block.partition_point(|item| item.number() <= n));
        let item = block.pop().context("missing receipt row")?;
        ensure!(item.number() == n, "discontinuous receipt range");
        item.record()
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
        self.store.rotate(&mut self.history, 0)?;
        self.invalidate_card()?;
        let batch = self.store.proofs(fresh, self.history.base.sent.number);
        self.store.append(&batch)?;
        let Batch::Acks(proofs) = batch else {
            unreachable!()
        };
        self.store.uncertain = true;
        for ack in proofs {
            ack.apply(&mut self.history)?;
        }
        self.store.uncertain = false;
        Ok(())
    }

    pub fn committed(&self, number: u64) -> Result<Option<Receipt>> {
        Ok(match self.delivery(number)? {
            Delivery::Waiting(_) => None,
            Delivery::Done(r) => Some(r),
        })
    }
}

#[cfg(test)]
mod tests;
