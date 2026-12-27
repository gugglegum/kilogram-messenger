//! Count native writes and calls into redb's file adapter, including its own metadata and repair.
//! These are bytes requested of the OS, not physical device measurements.
#[cfg(feature = "redb-control")]
use anyhow::{Result, ensure};
#[cfg(feature = "redb-control")]
use redb::{Database, ReadableDatabase, StorageBackend, backends::FileBackend};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
#[cfg(feature = "redb-control")]
use std::{
    fs::OpenOptions,
    io,
    path::Path,
    sync::{Mutex, MutexGuard},
};

#[cfg(feature = "redb-control")]
#[derive(Debug)]
struct Meter {
    file: FileBackend,
    counts: Arc<Counts>,
}

#[derive(Default, Debug)]
pub(crate) struct Counts {
    pub read: AtomicU64,
    pub written: AtomicU64,
    pub pages: AtomicU64,
    calls: AtomicU64,
    syncs: AtomicU64,
    resizes: AtomicU64,
}

#[derive(Default, Debug, Clone, Copy, serde::Serialize)]
pub struct Writes {
    pub bytes: u64,
    pub calls: u64,
    pub syncs: u64,
    pub resizes: u64,
}

#[derive(Clone)]
pub struct WriteMeter {
    pub(crate) db: Arc<Counts>,
    pub(crate) archive: Arc<Counts>,
    pub(crate) journal: Arc<Counts>,
    pub(crate) spool: Arc<Counts>,
    pub(crate) catalog: Option<Arc<Counts>>,
}

impl WriteMeter {
    /// Retain the meter across shutdown to include destructor writes.
    pub fn snapshot(&self) -> [Writes; 5] {
        [
            self.db.snapshot(),
            self.archive.snapshot(),
            self.journal.snapshot(),
            self.catalog
                .as_deref()
                .map(Counts::snapshot)
                .unwrap_or_default(),
            self.spool.snapshot(),
        ]
    }
}

impl Counts {
    pub fn write(&self, n: usize) {
        self.written.fetch_add(n as u64, Ordering::Relaxed);
        self.calls.fetch_add(1, Ordering::Relaxed);
    }
    pub fn sync(&self) {
        self.syncs.fetch_add(1, Ordering::Relaxed);
    }
    pub fn resize(&self) {
        self.resizes.fetch_add(1, Ordering::Relaxed);
    }
    fn snapshot(&self) -> Writes {
        Writes {
            bytes: self.written.load(Ordering::Relaxed),
            calls: self.calls.load(Ordering::Relaxed),
            syncs: self.syncs.load(Ordering::Relaxed),
            resizes: self.resizes.load(Ordering::Relaxed),
        }
    }
}

#[cfg(feature = "redb-control")]
pub(crate) use control::{Shared, open};
#[cfg(feature = "redb-control")]
mod control {
    use super::*;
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
            self.file.set_len(len)?;
            self.counts.resize();
            Ok(())
        }
        fn sync_data(&self) -> io::Result<()> {
            self.file.sync_data()?;
            self.counts.sync();
            Ok(())
        }
        fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
            self.file.write(offset, data)?;
            self.counts.write(data.len());
            if data.len().is_multiple_of(4096) {
                self.counts
                    .pages
                    .fetch_add(data.len() as u64, Ordering::Relaxed);
            }
            Ok(())
        }
        fn close(&self) -> io::Result<()> {
            self.file.close()
        }
    }

    // A single database/cache per profile. No lock is held during work on
    // immutable reads or sidecars. Only maintenance needs exclusive DB access.
    #[derive(Clone)]
    pub(crate) struct Shared(Arc<Mutex<Database>>);

    impl Shared {
        pub fn new(db: Database) -> Self {
            Self(Arc::new(Mutex::new(db)))
        }

        fn lock(&self) -> Result<MutexGuard<'_, Database>> {
            self.0
                .lock()
                .map_err(|_| anyhow::anyhow!("database lock poisoned"))
        }

        pub fn begin_read(&self) -> Result<redb::ReadTransaction> {
            Ok(self.lock()?.begin_read()?)
        }

        pub fn begin_write(&self) -> Result<redb::WriteTransaction> {
            Ok(self.lock()?.begin_write()?)
        }

        pub fn alone(&self, shared: bool) -> bool {
            Arc::strong_count(&self.0) == 1 + usize::from(shared)
        }

        pub fn exclusive(&self, shared: bool) -> Result<MutexGuard<'_, Database>> {
            let db = self.lock()?;
            // Besides this conversation the catalog can own one handle.
            // Other conversations and catalog cursors must release theirs.
            ensure!(self.alone(shared), "profile is busy");
            Ok(db)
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
}
