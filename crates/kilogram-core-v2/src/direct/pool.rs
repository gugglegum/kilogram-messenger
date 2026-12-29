//! Bound retained chat paths, separately from short-lived delivery work.
//! Only the nearest actual expiry wakes the owner. No directory sweep timer.
use super::*;
use std::collections::VecDeque;

const RETAINED: usize = 8;
const IDLE: Duration = Duration::from_secs(120);
const OUTBOUND: usize = 4;
const EXTRA_ROUNDS: usize = 2;
const IDLE_CLOSE: u32 = 0x4b47;

pub(super) fn startup(network: Network, active: bool, debt: bool) -> bool {
    !network.uses_relay() || !active || debt
}

pub(super) fn can_start(network: Network, running: usize, selected: bool) -> bool {
    if network.uses_relay() {
        running < OUTBOUND - usize::from(!selected)
    } else {
        running < 12
    }
}

pub(super) fn release(link: &Connection) {
    link.close(IDLE_CLOSE.into(), b"idle");
}

pub(super) fn released(error: &iroh::endpoint::ConnectionError) -> bool {
    matches!(error, iroh::endpoint::ConnectionError::ApplicationClosed(reason)
        if reason.error_code == IDLE_CLOSE.into())
}

struct Entry {
    scope: Id,
    last: Instant,
    // The owner sends its reply to the QUIC reader asynchronously. Do not
    // evict a just-served peer under pressure before that stream can finish.
    protect_until: Instant,
}

#[derive(Default)]
pub(super) struct Pool(VecDeque<Entry>);

impl Pool {
    pub fn touch(&mut self, scope: Id, now: Instant, incoming: bool) {
        let previous = self
            .0
            .iter()
            .position(|e| e.scope == scope)
            .and_then(|i| self.0.remove(i));
        let protect_until = if incoming {
            now + transport::WAIT
        } else {
            previous.map_or(now, |e| e.protect_until)
        };
        self.0.push_back(Entry {
            scope,
            last: now,
            protect_until,
        });
    }

    pub fn view_changed(&mut self, scope: Id, now: Instant) {
        if self.0.iter().any(|e| e.scope == scope) {
            self.touch(scope, now, false);
        }
    }

    // Charge the open view and busy streams first. Of the rest, keep
    // the most recently used paths. Never cancel an active delivery to
    // enforce the *idle* budget. Its completion will call schedule again.
    fn trim(
        &mut self,
        now: Instant,
        selected: Option<Id>,
        mut state: impl FnMut(Id) -> Option<(usize, bool)>,
    ) -> (Vec<Id>, Option<Instant>) {
        let mut capacity = RETAINED;
        let mut reserved = 0;
        let mut protected_wake = None;
        let mut idle = Vec::new();
        let mut drop = Vec::new();
        let mut next = None;
        let mut wake = |at| next = Some(next.map_or(at, |n: Instant| n.min(at)));
        self.0.retain(|entry| {
            let Some((cost, busy)) = state(entry.scope) else {
                return false;
            };
            if selected == Some(entry.scope) || busy {
                reserved += cost;
                capacity = capacity.saturating_sub(cost);
            } else if entry.protect_until > now {
                capacity = capacity.saturating_sub(cost);
                reserved += cost;
                let until = entry.protect_until;
                protected_wake = Some(protected_wake.map_or(until, |at: Instant| at.min(until)));
                wake(entry.last + IDLE);
            } else {
                idle.push((entry.scope, entry.last + IDLE, cost));
            }
            true
        });
        if reserved > RETAINED
            && let Some(at) = protected_wake
        {
            wake(at);
        }
        for (scope, until, cost) in idle.into_iter().rev() {
            if until <= now || cost > capacity {
                drop.push(scope);
            } else {
                capacity -= cost;
                wake(until);
            }
        }
        self.0.retain(|e| !drop.contains(&e.scope));
        (drop, next)
    }
}

impl Node {
    pub(super) fn retire_idle(&mut self, now: Instant, events: &mut Vec<Event>) -> Option<Instant> {
        if !self.network.uses_relay() {
            return None;
        }
        let (expired, next) = self.pool.trim(now, self.selected.map(|s| s.0), |id| {
            let p = self.peers.get(&id)?;
            (p.link.is_some() || p.routes.reachable())
                .then(|| (p.routes.weight(), p.flight.is_some()))
        });
        for id in expired {
            let Some(p) = self.peers.get_mut(&id) else {
                continue;
            };
            phase("chat_idle_release");
            if let Some(c) = p.link.take() {
                release(&c);
            }
            p.reverse = None;
            p.greeting = None;
            p.probe = None;
            events.extend(p.routes.retire(id));
        }
        next
    }

    pub(super) fn try_direct(
        &mut self,
        scope: Id,
        ep: Option<&Endpoint>,
        tasks: &mut JoinSet<()>,
        tx: &mpsc::Sender<RequestIn>,
    ) {
        let Some(ep) = ep else { return };
        if !self.network.uses_relay() {
            return;
        }
        let selected = self.selected.is_some_and(|s| s.0 == scope);
        // A background burst must leave space for the open chat. Skip
        // speculative attempts instead of queueing a job for every contact.
        if !selected && self.pool.0.len() > RETAINED {
            return;
        }
        let pending = self
            .pool
            .0
            .iter()
            .filter_map(|e| self.peers.get(&e.scope))
            .filter(|p| p.routes.attempting())
            .count();
        if pending >= EXTRA_ROUNDS - usize::from(!selected) {
            return;
        }
        if let Some(p) = self.peers.get_mut(&scope)
            && p.active
            && p.verified.is_some()
        {
            p.routes.arm_reciprocal(ep, self.network, tasks, scope, tx);
        }
    }
}

#[test]
fn direct_idle_budget_and_priority() {
    let net = Network::internet();
    assert!(!startup(net, true, false));
    assert!(startup(net, true, true) && startup(net, false, false));
    assert!(!can_start(net, 3, false) && can_start(net, 3, true) && !can_start(net, 4, true));
    let mut pool = Pool::default();
    let now = Instant::now();
    for i in 0..10 {
        pool.touch([i; 32], now, false);
    }
    let (closed, next) = pool.trim(now, Some([0; 32]), |id| Some((1, id[0] == 1)));
    assert_eq!(closed, vec![[3; 32], [2; 32]]);
    assert_eq!(pool.0.len(), RETAINED);
    assert_eq!(next, Some(now + IDLE));
    pool.touch([4; 32], now + IDLE, true);
    let (closed, _) = pool.trim(now + IDLE, Some([0; 32]), |_| Some((1, false)));
    assert_eq!(closed.len(), 6);
    assert_eq!(pool.0.len(), 2);
    pool.view_changed([0; 32], now + IDLE);
    let (closed, next) = pool.trim(now + IDLE * 2, None, |_| Some((1, false)));
    assert_eq!(closed.len(), 2);
    assert!(pool.0.is_empty() && next.is_none());
}
