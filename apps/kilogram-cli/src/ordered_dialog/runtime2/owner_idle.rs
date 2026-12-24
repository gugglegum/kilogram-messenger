//! One waiter per Owner. Producers own the data, the wakeup is just a hint.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    task::{Wake, Waker},
    time::Instant,
};

pub(super) fn wall_deadline(times: impl IntoIterator<Item = u64>, wall: u64) -> Option<Instant> {
    let next = times.into_iter().filter(|at| *at > wall).min()?;
    Instant::now().checked_add(std::time::Duration::from_secs(next - wall))
}

pub(super) async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

struct Signal(SyncSender<()>);

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        // A full slot already guarantees a rescan. Never drain it between
        // checking the sources and waiting, even if an earlier job finished.
        let _ = self.0.try_send(());
    }
}

pub(super) struct Waiter {
    pub waker: Waker,
    receiver: Receiver<()>,
}

impl Waiter {
    pub fn new() -> Self {
        let (sender, receiver) = sync_channel(1);
        Self {
            waker: Waker::from(Arc::new(Signal(sender))),
            receiver,
        }
    }

    #[cfg(test)]
    pub fn take_signal(&self) -> bool {
        self.receiver.try_recv().is_ok()
    }

    pub fn wait(&self, deadline: Option<Instant>) {
        if let Some(deadline) = deadline {
            let _ = self
                .receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()));
        } else {
            let _ = self.receiver.recv();
        }
    }
}

/// Poll in the chosen priority order, registering the same wakeup on both
/// queues when empty. A sender can enqueue and disconnect between polls.
/// Only Ready(None) proves a queue has also been drained.
pub(super) fn poll_job<T>(
    text: &mut tokio::sync::mpsc::Receiver<T>,
    files: &mut tokio::sync::mpsc::Receiver<T>,
    files_first: bool,
    cx: &mut std::task::Context<'_>,
) -> std::task::Poll<Option<(T, bool)>> {
    use std::task::Poll::{Pending, Ready};
    let (first, second) = if files_first {
        (files, text)
    } else {
        (text, files)
    };
    let drained = match first.poll_recv(cx) {
        Ready(Some(job)) => return Ready(Some((job, !files_first))),
        Ready(None) => true,
        Pending => false,
    };
    match second.poll_recv(cx) {
        Ready(Some(job)) => Ready(Some((job, files_first))),
        Ready(None) if drained => Ready(None),
        _ => Pending,
    }
}

/// Keep the same stop bit for synchronous commit guards and wake the owner
/// even if both command queues remain open.
#[derive(Clone)]
pub(super) struct Stop {
    flag: Arc<AtomicBool>,
    waker: Waker,
}

impl Stop {
    pub fn new(flag: Arc<AtomicBool>, waker: Waker) -> Self {
        Self { flag, waker }
    }

    pub fn load(&self, ordering: Ordering) -> bool {
        self.flag.load(ordering)
    }

    pub fn store(&self, value: bool, ordering: Ordering) {
        self.flag.store(value, ordering);
        self.waker.wake_by_ref();
    }
}

/// A normal round visits each enabled context once in each direction.
/// A priority turn does not use up a normal turn.
#[derive(Default)]
pub(super) struct Sweep {
    quiet: usize,
}

impl Sweep {
    pub fn idle(&mut self, contexts: usize, progress: bool, priority: bool) -> bool {
        if progress {
            self.quiet = 0;
            return false;
        }
        if !priority {
            self.quiet += 1;
        }
        if self.quiet < 2 * contexts {
            return false;
        }
        self.quiet = 0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{thread, time::Duration};

    #[test]
    fn no_lost_wake_before_wait_or_during_stop() {
        let waiter = Waiter::new();
        for _ in 0..32 {
            waiter.waker.wake_by_ref();
        }
        assert_eq!(waiter.receiver.try_recv(), Ok(()));
        assert!(waiter.receiver.try_recv().is_err());
        let flag = Arc::new(AtomicBool::new(false));
        let stop = Stop::new(flag.clone(), waiter.waker.clone());
        let (tx, rx) = sync_channel(1);
        let t = thread::spawn(move || {
            waiter.wait(Some(Instant::now()));
            tx.send(false).unwrap();
            waiter.wait(None);
            tx.send(flag.load(Ordering::Acquire)).unwrap();
        });
        assert!(!rx.recv_timeout(Duration::from_secs(5)).unwrap());
        stop.store(true, Ordering::Release);
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
        t.join().unwrap();
    }

    #[test]
    fn both_queues_share_a_signal_and_closing_either_wakes_the_waiter() {
        let waiter = Waiter::new();
        let mut cx = std::task::Context::from_waker(&waiter.waker);
        let (a, mut text) = tokio::sync::mpsc::channel(1);
        let (b, mut files) = tokio::sync::mpsc::channel(1);
        use std::task::Poll::{Pending, Ready};
        assert_eq!(poll_job(&mut text, &mut files, false, &mut cx), Pending);
        assert!(!waiter.take_signal());
        a.try_send(1).unwrap();
        b.try_send(2).unwrap();
        assert!(waiter.take_signal());
        assert!(!waiter.take_signal());
        assert_eq!(
            poll_job(&mut text, &mut files, true, &mut cx),
            Ready(Some((2, false)))
        );
        assert_eq!(
            poll_job(&mut text, &mut files, false, &mut cx),
            Ready(Some((1, true)))
        );
        assert_eq!(poll_job(&mut text, &mut files, true, &mut cx), Pending);
        drop(a);
        assert!(waiter.take_signal());
        assert_eq!(poll_job(&mut text, &mut files, false, &mut cx), Pending);
        b.try_send(3).unwrap();
        drop(b);
        assert!(waiter.take_signal());
        assert!(files.is_closed());
        assert_eq!(
            poll_job(&mut text, &mut files, false, &mut cx),
            Ready(Some((3, false)))
        );
        assert_eq!(poll_job(&mut text, &mut files, true, &mut cx), Ready(None));
    }

    #[test]
    fn only_future_wall_deadlines_schedule_a_wake() {
        assert!(super::wall_deadline([0, 5, 10], 10).is_none());
        let before = std::time::Instant::now();
        let at = super::wall_deadline([0, 5, 20, 12], 10).unwrap();
        let delta = std::time::Duration::from_secs(2);
        assert!(before + delta <= at && at <= std::time::Instant::now() + delta);
    }

    #[test]
    fn quiet_round_covers_both_directions_after_last_progress() {
        let mut sweep = Sweep::default();
        assert!(sweep.idle(0, false, false));
        assert!(!sweep.idle(2, false, false));
        assert!(!sweep.idle(2, true, false));
        assert!(!sweep.idle(2, false, true));
        for _ in 0..3 {
            assert!(!sweep.idle(2, false, false));
        }
        assert!(sweep.idle(2, false, false));
        assert!(!sweep.idle(1, false, false));
        assert!(sweep.idle(1, false, false));
    }
}
