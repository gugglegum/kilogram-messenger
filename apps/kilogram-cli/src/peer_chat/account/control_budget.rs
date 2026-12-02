//! One account-wide budget, including the initial invitation exchange.
//! An outgoing exchange cannot take the listener's last slot while it waits
//! for a reciprocal request/reply. Permits cover accepted blocking work too.
use super::*;

pub(super) struct ControlBudget {
    total: Arc<tokio::sync::Semaphore>,
    outgoing: Arc<tokio::sync::Semaphore>,
}
pub(super) struct Outgoing {
    _total: tokio::sync::OwnedSemaphorePermit,
    _outgoing: tokio::sync::OwnedSemaphorePermit,
}
impl ControlBudget {
    pub fn new() -> Self {
        Self {
            total: Arc::new(tokio::sync::Semaphore::new(2)),
            outgoing: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }
    pub fn try_outgoing(&self) -> Result<Outgoing> {
        let outgoing = self.outgoing.clone().try_acquire_owned()?;
        let total = self.total.clone().try_acquire_owned()?;
        Ok(Outgoing {
            _total: total,
            _outgoing: outgoing,
        })
    }
    pub async fn outgoing(&self) -> Result<Outgoing> {
        let outgoing = self.outgoing.clone().acquire_owned().await?;
        let total = self.total.clone().acquire_owned().await?;
        Ok(Outgoing {
            _total: total,
            _outgoing: outgoing,
        })
    }
    pub fn incoming_available(&self) -> bool {
        self.total.available_permits() > 0
    }
    pub fn incoming(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        Ok(self.total.clone().try_acquire_owned()?)
    }
    #[cfg(test)]
    pub fn legacy() -> Self {
        Self {
            total: Arc::new(tokio::sync::Semaphore::new(2)),
            outgoing: Arc::new(tokio::sync::Semaphore::new(2)),
        }
    }
    #[cfg(test)]
    pub fn active(&self) -> usize {
        2 - self.total.available_permits()
    }
}
