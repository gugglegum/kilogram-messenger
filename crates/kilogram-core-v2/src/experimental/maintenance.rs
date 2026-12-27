//! No periodic polling. The host arms at most one idle event after activity
//! and can re-arm on a power, storage or foreground-load change.
use super::*;

pub const QUIET: Duration = Duration::from_secs(30);
const MIN_DROP: u64 = 256 * 1024;
const RESERVE: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Maintenance {
    NotWorthwhile,
    Busy,
    InsufficientSpace,
    Completed { bytes_written: u64 },
}

impl Owner {
    pub fn maintenance_due(&self) -> bool {
        self.storage.store.credit >= MIN_DROP
            && !self.storage.store.uncertain
            && self.storage.store.alone()
            && self.pending.is_empty()
            && !self.checkpoint_pending()
    }

    /// The host owns the idle and volume signals. Probe free space lazily
    /// on the profile volume only after the other gates have passed.
    pub fn on_idle(
        &mut self,
        quiet: Duration,
        busy: bool,
        available: impl FnOnce() -> std::io::Result<u64>,
    ) -> Result<Maintenance> {
        self.ready()?;
        if self.storage.store.credit < MIN_DROP {
            return Ok(Maintenance::NotWorthwhile);
        }
        if busy || quiet < QUIET || !self.maintenance_due() {
            return Ok(Maintenance::Busy);
        }
        let cost = self.storage.store.metadata_len()?;
        if self.storage.store.credit < cost.div_ceil(8) {
            return Ok(Maintenance::NotWorthwhile);
        }
        if available()? < cost.saturating_add(RESERVE) {
            return Ok(Maintenance::InsufficientSpace);
        }
        Ok(Maintenance::Completed {
            bytes_written: self.compact_metadata()?,
        })
    }
}
