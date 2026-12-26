//! Count calls into redb's file adapter, including its own metadata and repair.
//! These are bytes requested of the OS, not physical device measurements.
use anyhow::{Result, ensure};
use redb::{Database, StorageBackend, backends::FileBackend};
use std::{
    fs::OpenOptions,
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Debug)]
struct Meter {
    file: FileBackend,
    counts: Arc<Counts>,
}

#[derive(Default, Debug)]
pub(crate) struct Counts {
    pub read: AtomicU64,
    pub written: AtomicU64,
}

impl StorageBackend for Meter {
    fn len(&self) -> io::Result<u64> {
        self.file.len()
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.file.read(offset, buf)?;
        self.counts
            .read
            .fetch_add(buf.len() as u64, Ordering::Relaxed);
        Ok(())
    }
    fn set_len(&self, len: u64) -> io::Result<()> {
        self.file.set_len(len)
    }
    fn sync_data(&self) -> io::Result<()> {
        self.file.sync_data()
    }
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.file.write(offset, data)?;
        self.counts
            .written
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        Ok(())
    }
    fn close(&self) -> io::Result<()> {
        self.file.close()
    }
}

pub(crate) fn open(path: &Path, create: bool, counts: Arc<Counts>) -> Result<Database> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(create)
        .open(path)?;
    ensure!(create || file.metadata()?.len() > 0, "missing hot store");
    let backend = Meter {
        file: FileBackend::new(file)?,
        counts,
    };
    Ok(Database::builder()
        .set_cache_size(4 * 1024 * 1024)
        .create_with_backend(backend)?)
}
