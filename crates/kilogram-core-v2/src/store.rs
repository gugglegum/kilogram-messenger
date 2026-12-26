//! Same sealed, ordered commits for an append file and an immediate redb table.
//! A bounded experimental tail only. Never truncate a suspect last record.
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};
use serde::Serialize;
use zeroize::Zeroizing;

use crate::{Batch, Id, decode};

pub const MAX_TAIL: u64 = 16 * 1024 * 1024;
const MAX_FRAME: usize = 512 * 1024;
const TABLE: TableDefinition<u64, &[u8]> = TableDefinition::new("kilogram2.batches.1");

#[derive(Clone, Copy, Debug, serde::Deserialize)]
pub enum Engine {
    Journal,
    Redb,
}

enum Medium {
    File(File),
    Table(Database),
}

#[derive(Default, Serialize, Clone, Copy)]
pub struct Stats {
    pub commits: u64,
    pub sealed_bytes: u64,
}

pub(crate) struct Store {
    medium: Medium,
    chain: Id,
    cipher: XChaCha20Poly1305,
    stats: Stats,
    pub(crate) uncertain: bool,
    #[cfg(test)]
    pub(crate) fault: Option<Fault>,
}

#[cfg(test)]
pub(crate) enum Fault {
    BeforeWrite,
    BeforeSync,
    AfterSync,
}

impl Store {
    pub fn open(
        path: &Path,
        engine: Engine,
        key: &Id,
        binding: Id,
        create: bool,
        mut replay: impl FnMut(Batch) -> Result<()>,
    ) -> Result<Self> {
        let medium = match engine {
            Engine::Journal => {
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(create)
                    .open(path)?;
                file.try_lock().context("profile already open")?;
                ensure!(
                    file.metadata()?.len() <= MAX_TAIL,
                    "tail requires checkpoint"
                );
                Medium::File(file)
            }
            Engine::Redb if create => {
                let file = File::create_new(path)?;
                Medium::Table(Database::builder().create_file(file)?)
            }
            Engine::Redb => Medium::Table(Database::open(path)?),
        };
        let mut state = Self {
            medium,
            chain: binding,
            cipher: XChaCha20Poly1305::new(key.into()),
            stats: Stats::default(),
            uncertain: false,
            #[cfg(test)]
            fault: None,
        };
        if !create {
            match &mut state.medium {
                Medium::File(file) => {
                    let mut file = file.try_clone()?;
                    let mut remaining = file.metadata()?.len();
                    while remaining != 0 {
                        let mut len = [0; 4];
                        file.read_exact(&mut len)?;
                        let size = u32::from_le_bytes(len) as usize;
                        ensure!(
                            (44..=MAX_FRAME).contains(&size) && size as u64 <= remaining,
                            "incomplete frame"
                        );
                        let mut bytes = vec![0; size];
                        bytes[..4].copy_from_slice(&len);
                        file.read_exact(&mut bytes[4..])?;
                        state.read(&bytes, &mut replay)?;
                        remaining -= size as u64;
                    }
                }
                Medium::Table(db) => {
                    let tx = db.begin_read()?;
                    let table = tx.open_table(TABLE)?;
                    for pair in table.iter()? {
                        let (key, value) = pair?;
                        ensure!(key.value() == state.stats.commits, "batch sequence");
                        state.read(value.value(), &mut replay)?;
                    }
                }
            }
            ensure!(state.stats.commits != 0, "missing profile");
            // A complete trailing write could have survived an ambiguous sync
            // in the system cache. Establish durability before serving proofs.
            if let Medium::File(file) = &state.medium {
                file.sync_all()?;
            }
        }
        Ok(state)
    }

    fn read(&mut self, data: &[u8], replay: &mut impl FnMut(Batch) -> Result<()>) -> Result<()> {
        ensure!(
            (44..=MAX_FRAME).contains(&data.len())
                && data[..4] == (data.len() as u32).to_le_bytes()
                && self.stats.sealed_bytes + data.len() as u64 <= MAX_TAIL,
            "frame size"
        );
        let body = Zeroizing::new(
            self.cipher
                .decrypt(
                    XNonce::from_slice(&data[4..28]),
                    Payload {
                        msg: &data[28..],
                        aad: &self.chain,
                    },
                )
                .map_err(|_| anyhow::anyhow!("batch authentication"))?,
        );
        replay(decode(&body)?)?;
        self.advance(data);
        Ok(())
    }

    fn advance(&mut self, bytes: &[u8]) {
        self.chain = *blake3::hash(bytes).as_bytes();
        self.stats.commits += 1;
        self.stats.sealed_bytes += bytes.len() as u64;
    }

    pub fn append(&mut self, batch: &Batch) -> Result<()> {
        ensure!(!self.uncertain, "reopen required");
        let payload = Zeroizing::new(postcard::to_allocvec(batch)?);
        let len = payload.len() + 44;
        ensure!(
            len <= MAX_FRAME && self.stats.sealed_bytes + len as u64 <= MAX_TAIL,
            "tail capacity"
        );
        let mut frame = Vec::with_capacity(len);
        frame.extend_from_slice(&(len as u32).to_le_bytes());
        let mut nonce = [0; 24];
        getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("nonce generation"))?;
        frame.extend_from_slice(&nonce);
        frame.extend(
            self.cipher
                .encrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: &payload,
                        aad: &self.chain,
                    },
                )
                .map_err(|_| anyhow::anyhow!("batch encryption"))?,
        );
        self.uncertain = true;
        #[cfg(test)]
        if matches!(self.fault, Some(Fault::BeforeWrite)) {
            anyhow::bail!("injected write failure");
        }
        match &mut self.medium {
            Medium::File(file) => {
                file.write_all(&frame)?;
                #[cfg(test)]
                if matches!(self.fault, Some(Fault::BeforeSync)) {
                    anyhow::bail!("injected before sync");
                }
                file.sync_all()?;
            }
            Medium::Table(db) => {
                let mut tx = db.begin_write()?;
                tx.set_durability(Durability::Immediate)?;
                {
                    let mut table = tx.open_table(TABLE)?;
                    ensure!(
                        table
                            .insert(self.stats.commits, frame.as_slice())?
                            .is_none(),
                        "existing commit"
                    );
                }
                tx.commit()?;
            }
        }
        #[cfg(test)]
        if matches!(self.fault, Some(Fault::AfterSync)) {
            anyhow::bail!("injected unknown outcome");
        }
        self.advance(&frame);
        self.uncertain = false;
        Ok(())
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }
}
