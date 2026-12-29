//! SQLCipher profile for Direct. Keep the handle on the owning thread.
//! Each directory contains one database shared by all dialog generations.
use super::*;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    path::Path,
    rc::Rc,
};
use storage::{Binding, CardReader, CommitResult, ProfileStore, Update};

mod connection;
#[cfg(all(windows, feature = "direct"))]
mod files;
#[cfg(all(windows, feature = "direct"))]
pub(crate) use files::{PART, Upload};
#[cfg(all(windows, feature = "direct"))]
mod contacts;
#[cfg(all(windows, feature = "direct"))]
pub(crate) use contacts::Observation;
mod read;
#[cfg(windows)]
mod windows;
mod write;
#[cfg(windows)]
pub use windows::WindowsProfile;
#[cfg(test)]
mod tests;

pub struct Database(Rc<Shared>);

#[derive(Serialize, Deserialize)]
enum Proof {
    One(Receipt),
    Range(RangeReceipt),
}

struct Shared {
    db: Connection,
    local: DeviceId,
    binding: Zeroizing<Id>,
    active: RefCell<BTreeSet<Id>>,
    uncertain: Cell<bool>,
    #[cfg(test)]
    lose_commit_reply: Cell<bool>,
    // Drop the database (and finish the last checkpoint) before the lease.
    _lock: File,
}

fn binding_key(key: &Id) -> Zeroizing<Id> {
    Zeroizing::new(blake3::derive_key(
        "kilogram.core2.sqlcipher.binding.1",
        key,
    ))
}

impl Shared {
    fn check(&self) -> Result<()> {
        ensure!(
            !self.uncertain.get(),
            "unknown profile outcome, reopen required"
        );
        Ok(())
    }

    fn validate(&self, b: &Binding<'_>) -> Result<()> {
        self.check()?;
        ensure!(
            self.local == b.local && self.binding == binding_key(b.key),
            "wrong profile"
        );
        ensure!(
            !self.active.borrow().contains(&b.scope),
            "dialog already open"
        );
        Ok(())
    }

    fn tag(&self, value: &impl Serialize) -> Result<[u8; 16]> {
        let hash = blake3::keyed_hash(&self.binding, &postcard::to_allocvec(value)?);
        Ok(hash.as_bytes()[..16].try_into()?)
    }

    fn session_tag(&self, scope: Id, prefix: Prefix, bytes: &[u8]) -> Result<[u8; 16]> {
        self.tag(&(
            "session",
            scope,
            prefix.sent,
            prefix.received,
            blake3::hash(bytes).as_bytes(),
        ))
    }

    fn encode_prefix(
        &self,
        scope: Id,
        peer: DeviceId,
        revision: i64,
        prefix: Prefix,
    ) -> Result<Vec<u8>> {
        let tag = self.tag(&("card", scope, peer, revision, prefix))?;
        Ok(postcard::to_allocvec(&(prefix, tag))?)
    }

    fn unpack(&self, row: &rusqlite::Row<'_>) -> Result<State> {
        let id = row.get(0)?;
        let scope = row.get(1)?;
        let peer = decode(&row.get::<_, Vec<u8>>(2)?)?;
        let revision = row.get(3)?;
        let (prefix, tag): (Prefix, [u8; 16]) = decode(&row.get::<_, Vec<u8>>(4)?)?;
        let read = u64::from_be_bytes(row.get(5)?);
        ensure!(
            tag == self.tag(&("card", scope, peer, revision, prefix))?
                && read <= prefix.received.number,
            "invalid projection"
        );
        Ok(State {
            id,
            scope,
            peer,
            revision,
            prefix,
            read,
        })
    }
}

#[derive(Clone, Copy)]
struct State {
    id: i64,
    scope: Id,
    peer: DeviceId,
    revision: i64,
    prefix: Prefix,
    read: u64,
}

pub struct Rows {
    // Only the unsaved tail needs transient arrival times.
    pub(crate) arrivals: std::collections::BTreeMap<u64, i64>,
    pub(crate) clear_draft: bool,
    #[cfg(all(windows, feature = "direct"))]
    pub(crate) upload: Option<(Id, Upload)>,
    inner: Rc<Shared>,
    state: State,
}

#[cfg(feature = "direct")]
impl Rows {
    pub(crate) fn read_through(&self) -> u64 {
        self.state.read
    }
}

impl Drop for Rows {
    fn drop(&mut self) {
        self.inner.active.borrow_mut().remove(&self.state.scope);
    }
}

pub struct Cards {
    inner: Rc<Shared>,
    through: i64,
}

impl CardReader for Cards {
    fn page(&mut self, limit: usize) -> Result<Vec<Card>> {
        self.inner.check()?;
        ensure!((1..=64).contains(&limit), "invalid page size");
        let mut stmt = self.inner.db.prepare_cached(
            "SELECT id,scope,peer,revision,prefix,read_through FROM dialogs
             WHERE id<=? ORDER BY id DESC LIMIT ?",
        )?;
        let mut rows = stmt.query(params![self.through, i64::try_from(limit)?])?;
        let mut next = 0;
        let mut page = Vec::with_capacity(limit);
        while let Some(row) = rows.next()? {
            let state = self.inner.unpack(row)?;
            next = state.id - 1;
            page.push(Card {
                scope: state.scope,
                peer: state.peer,
                incoming: state.prefix.received,
                outgoing: state.prefix.sent,
                outstanding: state.prefix.outstanding,
                read_through: state.read,
                needs_refresh: false,
            });
        }
        self.through = next;
        Ok(page)
    }
}

fn pickle(session: &Session) -> Result<Zeroizing<Vec<u8>>> {
    Ok(Zeroizing::new(serde_json::to_vec(&session.pickle())?))
}

impl Database {
    fn register(&self, state: State) -> Rows {
        self.0.active.borrow_mut().insert(state.scope);
        Rows {
            inner: self.0.clone(),
            arrivals: Default::default(),
            clear_draft: false,
            #[cfg(all(windows, feature = "direct"))]
            upload: None,
            state,
        }
    }
}

impl ProfileStore for Database {
    type Dialog = Rows;
    type Cards = Cards;

    fn create(path: &Path, local: DeviceId, key: &Id) -> Result<Self> {
        std::fs::create_dir(path)?;
        Self::connect(path, local, key, true)
    }

    fn open(path: &Path, local: DeviceId, key: &Id) -> Result<Self> {
        Self::connect(path, local, key, false)
    }

    fn snapshot(&self) -> Result<Cards> {
        self.0.check()?;
        let through = self
            .0
            .db
            .query_row("SELECT coalesce(max(id),0) FROM dialogs", [], |r| r.get(0))?;
        Ok(Cards {
            inner: self.0.clone(),
            through,
        })
    }

    fn insert(&self, b: Binding<'_>, session: &Session) -> Result<Rows> {
        self.insert_bound(b, session, false)
    }

    fn load(&self, b: Binding<'_>) -> Result<(Rows, Session)> {
        self.0.validate(&b)?;
        let mut stmt = self.0.db.prepare_cached(
            "SELECT d.id,d.scope,d.peer,d.revision,d.prefix,d.read_through,s.state,s.binding
             FROM dialogs d JOIN sessions s ON s.dialog=d.id WHERE d.scope=?",
        )?;
        let mut rows = stmt.query([b.scope])?;
        let row = rows.next()?.context("unknown generation")?;
        let state = self.0.unpack(row)?;
        ensure!(
            state.peer == b.peer && state.scope == b.scope,
            "wrong binding"
        );
        let bytes = Zeroizing::new(row.get::<_, Vec<u8>>(6)?);
        let tag: [u8; 16] = row.get(7)?;
        ensure!(
            tag == self.0.session_tag(b.scope, state.prefix, &bytes)?,
            "wrong session frontier"
        );
        let session = Session::from_pickle(serde_json::from_slice(&bytes)?);
        ensure!(
            Profile::generation(b.local, b.peer, &session)? == b.scope,
            "wrong session"
        );
        Ok((self.register(state), session))
    }

    fn owns(&self, d: &Rows) -> bool {
        Rc::ptr_eq(&self.0, &d.inner) && !self.0.uncertain.get()
    }

    fn commit_group(&self, updates: &mut [Update<'_, Rows>]) -> CommitResult {
        self.commit_all(updates)
    }
}

impl Database {
    fn insert_bound(&self, b: Binding<'_>, session: &Session, activate: bool) -> Result<Rows> {
        self.0.validate(&b)?;
        ensure!(
            Profile::generation(b.local, b.peer, session)? == b.scope,
            "wrong generation"
        );
        let prefix = Prefix::default();
        let blob = self.0.encode_prefix(b.scope, b.peer, 0, prefix)?;
        let state = pickle(session)?;
        let tag = self.0.session_tag(b.scope, prefix, &state)?;
        let peer = postcard::to_allocvec(&b.peer)?;
        let id = self.0.atomic(|tx| {
            tx.execute(
                "INSERT INTO dialogs(scope,peer,revision,prefix,read_through)
                 VALUES(?,?,0,?,zeroblob(8))",
                params![b.scope, peer, blob],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO sessions(dialog,state,binding) VALUES(?,?,?)",
                params![id, state.as_slice(), tag],
            )?;
            if activate {
                ensure!(tx.execute(
                    "UPDATE contacts SET pending=NULL WHERE scope=? AND peer=? AND pending IS NOT NULL",
                    params![b.scope,peer],
                )?==1,CommitError::Conflict);
            }
            Ok(id)
        })?;
        Ok(self.register(State {
            id,
            scope: b.scope,
            peer: b.peer,
            revision: 0,
            prefix,
            read: 0,
        }))
    }
}
