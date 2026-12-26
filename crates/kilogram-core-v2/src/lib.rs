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

mod store;
pub use store::{Engine, Stats};

pub type Id = [u8; 32];
pub type Request = [u8; 16];
pub const AGE: Duration = Duration::from_secs(300);
const MAX_ITEMS: usize = 256;
const MAX_BYTES: usize = 64 * 1024;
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
            self.event == row.event
                && self.envelope == row.wire
                && self.number == row.original.row.number,
            "receipt does not match"
        );
        receiver.verify(&self.statement(scope, receiver)?, &self.signature)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct Frontier {
    pub number: u64,
    pub event: Option<Id>,
}

#[derive(Serialize, Deserialize)]
struct Incoming {
    original: Original,
    wire: Id,
}

#[derive(Serialize, Deserialize)]
struct Outgoing {
    original: Original,
    envelope: Envelope,
}

// Only a commit changing the ratchet carries a session. No per-message
// intermediate session snapshots in a batch of incoming messages.
#[derive(Serialize, Deserialize)]
enum Batch {
    Start(Vec<u8>),
    Change {
        incoming: Vec<Incoming>,
        outgoing: Option<Outgoing>,
        session: Vec<u8>,
    },
    Ack(Receipt),
}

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

struct Sent {
    record: Record,
    delivery: Delivery,
}

enum Delivery {
    Waiting(Envelope),
    Done(Receipt),
}

#[derive(Default)]
struct History {
    sent: Vec<Sent>,
    received: Vec<Record>,
    requests: HashMap<Request, usize>,
    highest_proven: u64,
    outstanding: BTreeSet<u64>,
}

fn index(n: u64) -> Result<usize> {
    Ok(usize::try_from(n.checked_sub(1).context("zero ordinal")?)?)
}

impl History {
    fn outgoing(&self, n: u64) -> Result<&Sent> {
        self.sent.get(index(n)?).context("unknown outgoing")
    }

    fn insert_sent(&mut self, data: Outgoing) -> Result<()> {
        let row = &data.original.row;
        ensure!(
            index(row.number)? == self.sent.len()
                && row.number == data.envelope.number
                && row.previous == self.sent.last().map(|s| s.record.event)
                && !self.requests.contains_key(&row.request),
            "inconsistent outgoing"
        );
        self.requests.insert(row.request, self.sent.len());
        self.outstanding.insert(row.number);
        self.sent.push(Sent {
            record: Record::new(data.original, digest(&data.envelope)?)?,
            delivery: Delivery::Waiting(data.envelope),
        });
        Ok(())
    }

    fn insert_received(&mut self, data: Incoming) -> Result<()> {
        ensure!(
            index(data.original.row.number)? == self.received.len()
                && data.original.row.previous == self.received.last().map(|r| r.event),
            "inconsistent incoming"
        );
        self.received.push(Record::new(data.original, data.wire)?);
        Ok(())
    }

    fn finish(&mut self, ack: Receipt) -> Result<()> {
        let pos = index(ack.number)?;
        let sent = self.sent.get_mut(pos).context("missing message")?;
        ensure!(
            matches!(sent.delivery, Delivery::Waiting(_)),
            "duplicate durable ack"
        );
        self.highest_proven = self.highest_proven.max(ack.number);
        self.outstanding.remove(&ack.number);
        sent.delivery = Delivery::Done(ack);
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

pub struct Owner {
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
        let scope = profile.scope(&session)?;
        let mut store = store::Store::open(
            path,
            engine,
            &profile.storage_key,
            profile.chain(scope)?,
            true,
            |_| anyhow::bail!("unexpected prior data"),
        )?;
        store.append(&Batch::Start(serde_json::to_vec(&session.pickle())?))?;
        Ok(Self::new(
            profile,
            scope,
            store,
            History::default(),
            session,
        ))
    }

    pub fn open(path: &Path, engine: Engine, profile: Profile, scope: Id) -> Result<Self> {
        let mut history = History::default();
        let mut latest = None;
        let store = store::Store::open(
            path,
            engine,
            &profile.storage_key,
            profile.chain(scope)?,
            false,
            |batch| {
                match batch {
                    Batch::Start(bytes) => {
                        ensure!(latest.is_none(), "duplicate start");
                        latest = Some(Zeroizing::new(bytes));
                    }
                    Batch::Change {
                        incoming,
                        outgoing,
                        session,
                    } => {
                        ensure!(
                            latest.is_some()
                                && incoming.len() <= MAX_ITEMS
                                && (!incoming.is_empty() || outgoing.is_some()),
                            "bad change"
                        );
                        for row in incoming {
                            history.insert_received(row)?;
                        }
                        if let Some(sent) = outgoing {
                            history.insert_sent(sent)?;
                        }
                        latest = Some(Zeroizing::new(session));
                    }
                    Batch::Ack(ack) => {
                        let prior = &history.outgoing(ack.number)?.record;
                        ensure!(
                            ack.event == prior.event && ack.envelope == prior.wire,
                            "ack binding"
                        );
                        history.finish(ack)?;
                    }
                }
                Ok(())
            },
        )?;
        // Replay trusts locally authenticated commits, not external transcripts.
        let session =
            Session::from_pickle(serde_json::from_slice(&latest.context("missing session")?)?);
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
        Ok(self.history.outstanding.len())
    }

    pub fn lookup(&self, request: Request) -> Result<Option<(u64, Id)>> {
        self.ready()?;
        Ok(self.history.requests.get(&request).map(|&i| {
            let r = &self.history.sent[i].record;
            (r.original.row.number, r.event)
        }))
    }

    pub fn row(&self, outgoing: bool, number: u64) -> Result<(&Row, Id)> {
        self.ready()?;
        let r = if outgoing {
            &self.history.outgoing(number)?.record
        } else {
            self.history
                .received
                .get(index(number)?)
                .context("not durable")?
        };
        Ok((&r.original.row, r.event))
    }

    /// Volatile preview only. Never a source of proofs or durable cursors.
    pub fn buffered(&self, number: u64) -> Result<Option<&Row>> {
        self.ready()?;
        Ok(index(number)?
            .checked_sub(self.history.received.len())
            .and_then(|n| self.pending.get(n))
            .map(|data| &data.original.row))
    }

    pub fn send(&mut self, request: Request, text: String) -> Result<Id> {
        self.ready()?;
        if let Some((n, event)) = self.lookup(request)? {
            ensure!(self.row(true, n)?.0.text == text, "request conflict");
            return Ok(event);
        }
        ensure!(!text.is_empty() && text.len() <= MAX_TEXT, "text length");
        let number = self.history.sent.len() as u64 + 1;
        let row = Row {
            number,
            request,
            previous: self.history.sent.last().map(|s| s.record.event),
            text,
        };
        let signer = &self.profile.signer;
        let signature = signer
            .sign(&Original::unsigned(self.scope, signer.device_id(), &row)?)
            .to_vec();
        let original = Original { row, signature };
        let mut trial = Session::from_pickle(self.session.pickle());
        let plaintext = Zeroizing::new(postcard::to_allocvec(&original)?);
        let (kind, bytes) = trial.encrypt(&*plaintext)?.to_parts();
        let outgoing = Outgoing {
            original,
            envelope: Envelope {
                number,
                kind: kind.try_into()?,
                bytes,
            },
        };
        self.commit(Some(outgoing), trial)?;
        Ok(self.history.outgoing(number)?.record.event)
    }

    pub fn envelope(&self, number: u64) -> Result<Option<&Envelope>> {
        self.ready()?;
        Ok(match &self.history.outgoing(number)?.delivery {
            Delivery::Waiting(e) => Some(e),
            Delivery::Done(_) => None,
        })
    }

    pub fn receive(&mut self, now: Instant, envelope: Envelope) -> Result<Id> {
        self.advance(now)?;
        ensure!(envelope.bytes.len() <= MAX_BYTES, "oversize envelope");
        let pos = index(envelope.number)?;
        let wire = digest(&envelope)?;
        let saved = self.history.received.len();
        if let Some(existing) = self.history.received.get(pos) {
            ensure!(wire == existing.wire, "different envelope");
            return Ok(existing.event);
        }
        if let Some(existing) = self.pending.get(pos - saved) {
            ensure!(wire == existing.wire, "different pending envelope");
            return digest(&existing.original);
        }
        ensure!(pos == saved + self.pending.len(), "gap");
        let msg = OlmMessage::from_parts(envelope.kind.into(), &envelope.bytes)?;
        let mut trial = Session::from_pickle(self.session.pickle());
        let plain = Zeroizing::new(trial.decrypt(&msg)?);
        let original: Original = decode(&plain)?;
        original.verify(self.scope, self.profile.peer)?;
        let previous = match self.pending.last() {
            Some(data) => Some(digest(&data.original)?),
            None => self.history.received.last().map(|r| r.event),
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
            self.commit(None, Session::from_pickle(self.session.pickle()))?;
        }
        Ok(())
    }

    fn commit(&mut self, outgoing: Option<Outgoing>, session: Session) -> Result<()> {
        let snapshot = serde_json::to_vec(&session.pickle())?;
        let batch = Batch::Change {
            incoming: std::mem::take(&mut self.pending),
            outgoing,
            session: snapshot,
        };
        let result = self.store.append(&batch);
        let Batch::Change {
            incoming, outgoing, ..
        } = batch
        else {
            unreachable!()
        };
        if let Err(err) = result {
            self.pending = incoming;
            return Err(err);
        }
        self.store.uncertain = true;
        for data in incoming {
            self.history.insert_received(data)?;
        }
        if let Some(data) = outgoing {
            self.history.insert_sent(data)?;
        }
        self.session = session;
        self.pending_bytes = 0;
        self.due = None;
        self.store.uncertain = false;
        Ok(())
    }

    pub fn frontier(&self) -> Result<Frontier> {
        self.ready()?;
        let rows = &self.history.received;
        Ok(Frontier {
            number: rows.len() as u64,
            event: rows.last().map(|r| r.event),
        })
    }

    /// Validate before offering the missing suffix. This never retires debt.
    pub fn resume(&self, point: Frontier) -> Result<impl Iterator<Item = (u64, bool)> + '_> {
        self.ready()?;
        let expected = if point.number == 0 {
            None
        } else {
            Some(self.history.outgoing(point.number)?.record.event)
        };
        ensure!(
            point.event == expected && point.number >= self.history.highest_proven,
            "unproven frontier"
        );
        Ok(self
            .history
            .outstanding
            .iter()
            .map(move |&n| (n, n <= point.number)))
    }

    pub fn receipt(&self, number: u64) -> Result<Option<Receipt>> {
        self.ready()?;
        let Some(row) = self.history.received.get(index(number)?) else {
            return Ok(None);
        };
        let mut ack = Receipt {
            number,
            event: row.event,
            envelope: row.wire,
            signature: vec![],
        };
        let signer = &self.profile.signer;
        ack.signature = signer
            .sign(&ack.statement(self.scope, signer.device_id())?)
            .to_vec();
        Ok(Some(ack))
    }

    pub fn acknowledge(&mut self, ack: Receipt) -> Result<()> {
        self.ready()?;
        let sent = self.history.outgoing(ack.number)?;
        if let Delivery::Done(prior) = &sent.delivery {
            ensure!(prior == &ack, "different proof");
            return Ok(());
        }
        ack.check(self.scope, self.profile.peer, &sent.record)?;
        self.store.append(&Batch::Ack(ack.clone()))?;
        self.history.finish(ack)
    }

    pub fn committed(&self, number: u64) -> Result<Option<&Receipt>> {
        self.ready()?;
        Ok(match &self.history.outgoing(number)?.delivery {
            Delivery::Waiting(_) => None,
            Delivery::Done(r) => Some(r),
        })
    }
}

#[cfg(test)]
mod tests;
