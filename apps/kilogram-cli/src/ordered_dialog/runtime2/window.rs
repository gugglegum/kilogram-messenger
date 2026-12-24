//! Hard per-context shares of the profile scheduling window. Debt remains on disk.
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
pub(crate) struct RefWindow2 {
    limits: [usize; MAX_CONTEXTS],
    current: [AtomicUsize; MAX_CONTEXTS],
    peak: [AtomicUsize; MAX_CONTEXTS],
    total: AtomicUsize,
    turns: AtomicUsize,
    pair_turns: [AtomicUsize; 4],
    contacts: bool,
    blocked: std::sync::atomic::AtomicBool,
    released: std::sync::atomic::AtomicBool,
    owner: std::sync::OnceLock<std::task::Waker>,
}
pub(crate) struct RefPermit2 {
    window: Arc<RefWindow2>,
    c: usize,
    count: usize,
}
impl RefWindow2 {
    pub fn new(enabled: &[u8]) -> Arc<Self> {
        let mut limits = [0; MAX_CONTEXTS];
        for c in enabled {
            limits[context_index(*c)] = if enabled.len() == 2 { 64 } else { 128 };
        }
        Self::with_limits(limits, false)
    }
    pub fn new_contacts() -> Arc<Self> {
        Self::with_limits([64; MAX_CONTEXTS], true)
    }
    fn with_limits(limits: [usize; MAX_CONTEXTS], contacts: bool) -> Arc<Self> {
        Arc::new(Self {
            limits,
            current: std::array::from_fn(|_| AtomicUsize::new(0)),
            peak: std::array::from_fn(|_| AtomicUsize::new(0)),
            total: AtomicUsize::new(0),
            turns: AtomicUsize::new(0),
            pair_turns: std::array::from_fn(|_| AtomicUsize::new(0)),
            contacts,
            blocked: false.into(),
            released: false.into(),
            owner: Default::default(),
        })
    }
    pub(super) fn take_release(&self) -> bool {
        self.released.swap(false, Ordering::AcqRel)
    }

    pub(super) fn bind_owner(&self, waker: std::task::Waker) {
        let _ = self.owner.set(waker);
    }

    pub(super) fn reserve_or_wake(self: &Arc<Self>, c: u8, count: usize) -> Result<RefPermit2> {
        if let Ok(permit) = self.reserve(c, count) {
            return Ok(permit);
        }
        // Arm before the second attempt to cover a release racing the first.
        self.blocked.store(true, Ordering::Release);
        self.reserve(c, count)
    }

    pub fn reserve(self: &Arc<Self>, c: u8, count: usize) -> Result<RefPermit2> {
        ensure!(
            context_index(c) < if self.contacts { MAX_CONTEXTS } else { 2 } && count > 0,
            "window reservation"
        );
        let c = context_index(c);
        // A noisy relationship cannot hold both account turns through its two
        // contexts. Legacy scheduling retains its original per-context shares.
        if self.contacts {
            self.pair_turns[(c % db::contacts::MAX_CONTEXTS) / 2]
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .map_err(|_| anyhow::anyhow!("SchedulingWindowBusy"))?;
            if self
                .turns
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    (n < 2).then_some(n + 1)
                })
                .is_err()
            {
                self.pair_turns[(c % db::contacts::MAX_CONTEXTS) / 2].store(0, Ordering::Release);
                anyhow::bail!("SchedulingWindowBusy");
            }
        }
        if self
            .total
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(count).filter(|n| *n <= 128)
            })
            .is_err()
        {
            self.release_turn(c);
            anyhow::bail!("SchedulingWindowBusy");
        }
        let old = match self.current[c].fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            used.checked_add(count).filter(|n| *n <= self.limits[c])
        }) {
            Ok(old) => old,
            Err(_) => {
                self.total.fetch_sub(count, Ordering::AcqRel);
                self.release_turn(c);
                anyhow::bail!("SchedulingWindowBusy");
            }
        };
        self.peak[c].fetch_max(old + count, Ordering::Relaxed);
        Ok(RefPermit2 {
            window: self.clone(),
            c,
            count,
        })
    }
    fn release_turn(&self, c: usize) {
        if self.contacts {
            self.turns.fetch_sub(1, Ordering::AcqRel);
            self.pair_turns[(c % db::contacts::MAX_CONTEXTS) / 2].store(0, Ordering::Release);
        }
    }
    /// Existing two-context callers keep their exact local API/serialized view.
    pub fn snapshot(&self) -> ([usize; 2], [usize; 2], [usize; 2]) {
        (
            std::array::from_fn(|c| self.limits[c]),
            std::array::from_fn(|c| self.current[c].load(Ordering::Acquire)),
            std::array::from_fn(|c| self.peak[c].load(Ordering::Acquire)),
        )
    }
    pub fn account_snapshot(&self) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
        let n = if self.contacts { MAX_CONTEXTS } else { 2 };
        (
            self.limits[..n].to_vec(),
            (0..n)
                .map(|c| self.current[c].load(Ordering::Acquire))
                .collect(),
            (0..n)
                .map(|c| self.peak[c].load(Ordering::Acquire))
                .collect(),
        )
    }
}
impl Drop for RefPermit2 {
    fn drop(&mut self) {
        self.window.current[self.c].fetch_sub(self.count, Ordering::AcqRel);
        self.window.total.fetch_sub(self.count, Ordering::AcqRel);
        self.window.release_turn(self.c);
        if self.window.blocked.swap(false, Ordering::AcqRel)
            && let Some(waker) = self.window.owner.get()
        {
            self.window.released.store(true, Ordering::Release);
            waker.wake_by_ref();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multi_contact_window_is_global_and_noisy_pair_leaves_second_turn_available() -> Result<()> {
        let w = RefWindow2::new_contacts();
        let waiter = owner_idle::Waiter::new();
        w.bind_owner(waiter.waker.clone());
        let c = w.reserve(2, 64)?;
        assert!(w.reserve_or_wake(3, 1).is_err());
        assert!(!waiter.take_signal());
        assert!(w.reserve(3, 1).is_err());
        let b = w.reserve(0, 64)?;
        assert_eq!(w.total.load(Ordering::Acquire), 128);
        assert!(w.reserve(4, 1).is_err());
        drop(c);
        assert!(waiter.take_signal());
        assert!(w.take_release());
        assert!(!w.take_release());
        let d = w.reserve(4, 64)?;
        assert_eq!(w.account_snapshot().1.iter().sum::<usize>(), 128);
        drop(b);
        drop(d);
        assert_eq!(w.total.load(Ordering::Acquire), 0);
        assert_eq!(w.turns.load(Ordering::Acquire), 0);
        for context in 0..8 {
            drop(w.reserve(context, 64)?);
        }
        assert!(w.reserve(8, 1).is_err());
        assert!(w.reserve(0, 65).is_err());
        assert_eq!(w.total.load(Ordering::Acquire), 0);
        assert_eq!(w.turns.load(Ordering::Acquire), 0);
        Ok(())
    }
    #[test]
    fn multi_contact_window_keeps_ordinary_single_and_two_context_limits() -> Result<()> {
        let one = RefWindow2::new(&[1]);
        let a = one.reserve(1, 128)?;
        assert!(one.reserve(0, 1).is_err());
        assert!(one.reserve(1, 1).is_err());
        drop(a);
        assert_eq!(one.snapshot().0, [0, 128]);
        let two = RefWindow2::new(&[0, 1]);
        let a = two.reserve(0, 32)?;
        let b = two.reserve(0, 32)?;
        let c = two.reserve(1, 64)?;
        assert_eq!(two.snapshot().1, [64, 64]);
        drop(a);
        drop(b);
        drop(c);
        assert_eq!(two.snapshot().1, [0, 0]);
        Ok(())
    }
}
