//! Profile directory and optional cross-dialog commits. No history pages,
//! session pickles or checkpoint roots travel through this directory.
#[path = "catalog/common.rs"]
mod common;
#[path = "catalog/directory.rs"]
mod directory;
#[path = "catalog/joint.rs"]
mod joint;
use super::{
    Owner,
    store::{seal, unseal},
    store_io,
};
use crate::Card;
use crate::{DeviceId, Frontier, Id, Prefix, decode, digest};
use anyhow::{Context, Result, ensure};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
pub(crate) use common::Registration;
pub(crate) use directory::Shared;
use directory::{Directory, Location, Source, Target};

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex, atomic::Ordering},
};
use zeroize::Zeroizing;

const MAX_CARDS: usize = 64;

#[derive(Clone)]
struct Keys {
    cipher: XChaCha20Poly1305,
    binding: Id,
}

pub(crate) struct Part {
    pub scope: Id,
    pub generation: u64,
    pub anchor: Id,
    pub pos: u16,
    pub frame: Vec<u8>,
}

struct Inner {
    book: Shared,
    path: std::path::PathBuf,
    local: DeviceId,
    keys: Keys,
    lookup_key: Zeroizing<Id>,
    active: Mutex<BTreeSet<Id>>,
    counts: Arc<store_io::Counts>,
}

pub struct Catalog(Arc<Inner>);

/// The offsets refer to immutable bytes. The old file stays alive if the
/// directory is repacked while this cursor is still in use.
pub struct Cards {
    source: Source,
    keys: Keys,
    rows: Vec<(u64, Location)>,
    at: usize,
    _lease: Shared,
}
impl Cards {
    pub fn cache(&self) -> Option<(u64, usize)> {
        None
    }
    pub fn remaining(&self) -> u64 {
        (self.rows.len() - self.at) as u64
    }
    pub fn decoded(&self) -> u64 {
        self.at as u64
    }
    /// Strict callers retain their cursor on failure.
    pub fn page(&mut self, limit: usize) -> Result<Vec<Card>> {
        let start = self.at;
        let result = self
            .page_entries(limit)?
            .into_iter()
            .collect::<Result<Vec<_>>>();
        if result.is_err() {
            self.at = start;
        }
        result
    }
    /// A damaged card has its own error and consumes just its own position.
    /// No scope or peer is inferred from an unauthenticated value.
    pub fn page_entries(&mut self, limit: usize) -> Result<Vec<Result<Card>>> {
        ensure!(
            (1..=MAX_CARDS).contains(&limit),
            "invalid catalog page size"
        );
        let end = self.rows.len().min(self.at + limit);
        let mut rows = Vec::with_capacity(end - self.at);
        for &(rank, loc) in &self.rows[self.at..end] {
            rows.push(
                self.source
                    .read(loc)
                    .and_then(|bytes| self.keys.decode_card(rank, &bytes)),
            );
        }
        self.at = end;
        Ok(rows)
    }
}

impl Catalog {
    pub fn first_page(
        path: &Path,
        local: DeviceId,
        key: &Id,
        limit: usize,
    ) -> Result<(Vec<Card>, Option<Self>)> {
        Ok((Self::browse(path, local, key)?.page(limit)?, None))
    }
    pub fn browse(path: &Path, local: DeviceId, key: &Id) -> Result<Cards> {
        Self::access(path, local, key, crate::experimental::store::Access::Browse)?.snapshot()
    }
    pub fn create(path: &Path, local: DeviceId, key: &Id) -> Result<Self> {
        Self::access(path, local, key, crate::experimental::store::Access::Create)
    }
    pub fn open(path: &Path, local: DeviceId, key: &Id) -> Result<Self> {
        Self::access(path, local, key, crate::experimental::store::Access::Resume)
    }
    fn access(
        path: &Path,
        local: DeviceId,
        key: &Id,
        access: crate::experimental::store::Access,
    ) -> Result<Self> {
        let counts = Arc::new(store_io::Counts::default());
        let keys = Keys::new(local, key)?;
        let book = Shared::open(path, &keys, counts.clone(), access)?;
        Ok(Self(Arc::new(Inner {
            book,
            path: std::path::absolute(path)?,
            local,
            counts,
            lookup_key: Zeroizing::new(blake3::derive_key("kilogram2.catalog.index.1", key)),
            keys,
            active: Mutex::new(BTreeSet::new()),
        })))
    }
    pub fn read_bytes(&self) -> u64 {
        self.0.counts.read.load(Ordering::Relaxed)
    }
    pub fn snapshot(&self) -> Result<Cards> {
        let book = self.0.book.lock()?;
        Ok(Cards {
            source: book.source.clone(),
            keys: self.0.keys.clone(),
            rows: book
                .rows
                .iter()
                .rev()
                .map(|(&rank, &loc)| (rank, loc))
                .collect(),
            at: 0,
            _lease: self.0.book.clone(),
        })
    }
    fn database(&self) -> crate::experimental::store::ProfileDb {
        crate::experimental::store::ProfileDb {
            book: self.0.book.clone(),
            counts: self.0.counts.clone(),
        }
    }
}

type Updates = Vec<(Target, Vec<u8>)>;
impl Inner {
    fn save(&self, card: Card, attaching: bool) -> Result<Card> {
        let mut book = self.book.lock()?;
        let mut updates = vec![];
        let result = self.prepare(&book, card, attaching, &mut updates)?;
        if !updates.is_empty() {
            book.append(updates)?;
        }
        Ok(result)
    }
    fn prepare(
        &self,
        book: &Directory,
        mut card: Card,
        attaching: bool,
        updates: &mut Updates,
    ) -> Result<Card> {
        let key = *blake3::keyed_hash(&self.lookup_key, &card.scope).as_bytes();
        let latest = || {
            book.rows
                .last_key_value()
                .map_or(0, |(r, _)| *r)
                .checked_add(1)
                .context("rank capacity")
        };
        let rank = if let Some(&rank) = book.by_key.get(&key) {
            let loc = *book.rows.get(&rank).context("missing card")?;
            let old = self.keys.decode_card(rank, &book.source.read(loc)?)?;
            ensure!(
                old.scope == card.scope && old.peer == card.peer,
                "wrong catalog binding"
            );
            if attaching {
                card.read_through = old.read_through;
            }
            for (prev, next) in [(old.incoming, card.incoming), (old.outgoing, card.outgoing)] {
                ensure!(
                    prev.number < next.number || prev == next,
                    "conversation behind catalog"
                );
            }
            ensure!(
                old.read_through <= card.read_through && card.read_through <= card.incoming.number,
                "invalid read marker"
            );
            if old == card {
                return Ok(card);
            }
            if old.incoming != card.incoming || old.outgoing != card.outgoing {
                latest()?
            } else {
                rank
            }
        } else {
            ensure!(attaching, "lost catalog binding");
            latest()?
        };
        let data = seal(
            &self.keys.cipher,
            &digest(&(self.keys.binding, rank))?,
            &card,
        )?;
        updates.push((Target::Card { key, rank }, data));
        Ok(card)
    }
    fn commit(&self, parts: Vec<Part>, dirty: Vec<Card>) -> Result<()> {
        let mut book = self.book.lock()?;
        let mut updates = vec![];
        for card in dirty {
            self.prepare(&book, card, false, &mut updates)?;
        }
        for Part {
            scope,
            generation,
            anchor,
            pos,
            frame,
        } in parts
        {
            book.validate_next(scope, generation, anchor, pos)?;
            updates.push((
                Target::Piece {
                    scope,
                    generation,
                    anchor,
                    pos,
                },
                frame,
            ));
        }
        book.append(updates)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "scale"]
    fn native_directory_reports_one_bad_card_and_retains_healthy_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("account");
        let local = crate::DeviceIdentity::generate()?.device_id();
        let db = Catalog::create(&path, local, &[8; 32])?;
        for i in 1..=130u64 {
            db.0.save(
                Card {
                    scope: digest(&i)?,
                    peer: local,
                    incoming: Frontier::default(),
                    outgoing: Frontier::default(),
                    outstanding: 0,
                    read_through: 0,
                    needs_refresh: false,
                },
                true,
            )?;
        }
        let offset = db.0.book.lock()?.rows[&129].at;
        drop(db);
        let mut data = std::fs::read(&path)?;
        data[offset as usize + 24] ^= 1;
        std::fs::write(&path, &data)?;
        let mut cards = Catalog::browse(&path, local, &[8; 32])?;
        assert!(cards.page(20).is_err());
        assert_eq!(cards.remaining(), 130);
        let mut rank = 130u64;
        while cards.remaining() > 0 {
            for card in cards.page_entries(20)? {
                if rank == 129 {
                    assert!(card.is_err());
                } else {
                    assert_eq!(card?.scope, digest(&rank)?);
                }
                rank -= 1;
            }
        }
        assert_eq!(rank, 0);
        Ok(())
    }
}
