//! User-scoped key envelope. The database and its key file form one profile.
//! This is not a portable backup, an identity store or a separate app password.
use super::*;
use std::{
    fs::File,
    io::{Read, Write},
};
use stellar_agent_windows_identity::{dpapi_protect, dpapi_unprotect};

pub(super) const KEY_FILE: &str = "key.dpapi";
const MAGIC: &[u8] = b"Kilogram-SQLCipher-1\0";

pub struct WindowsProfile {
    pub(super) database: Database,
    key: Zeroizing<Id>,
}

fn read_key(path: &Path) -> Result<Zeroizing<Id>> {
    let mut blob = Vec::new();
    File::open(path.join(KEY_FILE))?
        .take(16385)
        .read_to_end(&mut blob)?;
    ensure!((1..=16384).contains(&blob.len()), "invalid key file size");
    let bytes = Zeroizing::new(dpapi_unprotect(&blob)?);
    let raw = bytes
        .strip_prefix(MAGIC)
        .context("unknown protected key format")?;
    Ok(Zeroizing::new(raw.try_into()?))
}

impl WindowsProfile {
    /// Requires a fresh profile directory. Never overwrite an earlier attempt.
    pub fn create(path: &Path, local: DeviceId) -> Result<Self> {
        let mut key = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *key).map_err(|_| anyhow::anyhow!("random key unavailable"))?;
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAGIC.len() + key.len()));
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&*key);
        let blob = dpapi_protect(&bytes)?;
        std::fs::create_dir(path)?;
        let mut file = File::create_new(path.join(KEY_FILE))?;
        file.write_all(&blob)?;
        file.sync_all()?;
        drop(file);
        ensure!(read_key(path)? == key, "key readback mismatch");
        let database = Database::connect(path, local, &key, true)?;
        Ok(Self { database, key })
    }

    pub fn open(path: &Path, local: DeviceId) -> Result<Self> {
        let key = read_key(path)?;
        let database = Database::open(path, local, &key)?;
        Ok(Self { database, key })
    }

    pub(super) fn profile(&self, signer: DeviceIdentity, peer: DeviceId) -> Profile {
        Profile {
            signer,
            peer,
            storage_key: self.key.clone(),
        }
    }

    pub fn create_dialog(
        &self,
        signer: DeviceIdentity,
        peer: DeviceId,
        session: Session,
    ) -> Result<Dialog<Rows>> {
        self.database
            .create_dialog(self.profile(signer, peer), session)
    }

    pub fn open_dialog(
        &self,
        signer: DeviceIdentity,
        peer: DeviceId,
        scope: Id,
    ) -> Result<Dialog<Rows>> {
        self.database.open_dialog(self.profile(signer, peer), scope)
    }

    pub fn snapshot(&self) -> Result<Cards> {
        self.database.snapshot()
    }

    pub fn commit_ready(&self, ready: Vec<Ready<'_, Rows>>) -> Result<Vec<Vec<Id>>> {
        self.database.commit_ready(ready)
    }
}
