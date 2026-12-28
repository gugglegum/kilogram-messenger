//! Pure decisions shared by the Internet transport and its offline checks.
use n0_future::time::Instant;
use std::time::Duration;

/// Expected mapping for a single idle recheck. The caller must confirm
/// it independently on this same binding before skipping a QAD round.
pub fn idle_recheck(
    idle_periodic: bool,
    deferred_last: bool,
    epoch: Option<u64>,
    observed_epoch: Option<u64>,
    fresh: bool,
    mapping: Option<std::net::SocketAddrV4>,
) -> Option<std::net::SocketAddrV4> {
    if idle_periodic && !deferred_last && fresh && Some(epoch?) == observed_epoch {
        mapping
    } else {
        None
    }
}

/// One optional deadline on a busy WebSocket. A single outgoing batch
/// may just be a QUIC ACK. Do not expect any reply to it.
#[derive(Debug, Default)]
pub struct RelayWatch {
    first: Option<Instant>,
    due: Option<Instant>,
    pending: Option<[u8; 8]>,
}

impl RelayWatch {
    /// Two writes without an intervening read arm one demand check.
    /// For speculative paths retain the previous sustained-silence rule.
    pub fn wrote(&mut self, now: Instant, known_peer: bool) {
        if self.pending.is_some() || self.due.is_some() {
            return;
        }
        if let Some(first) = self.first {
            let deadline = first + Duration::from_secs(1);
            if known_peer || now >= deadline {
                self.due = Some(deadline);
            }
        } else {
            self.first = Some(now);
        }
    }

    /// Absent while idle or waiting for the current ping.
    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }

    /// Never replace a live PingTracker timeout with a later one.
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Record the one ping that can satisfy the transport health check.
    pub fn sent(&mut self, ping: [u8; 8]) {
        self.pending = Some(ping);
        self.first = None;
        self.due = None;
    }

    /// Any read cancels demand. Only the matching pong clears a sent ping.
    pub fn received(&mut self, pong: Option<[u8; 8]>) -> bool {
        self.first = None;
        self.due = None;
        if pong.is_some() && self.pending == pong {
            self.pending = None;
            return true;
        }
        false
    }
}

/// Rank completed HTTP probes together. A QUIC RTT and a fresh TLS + HTTP
/// request are not comparable quantities. The latter tests the TCP service
/// used for relaying, including establishment. No geographic assumptions.
pub fn web_order<'a, K: Clone + 'a>(
    samples: impl Iterator<Item = (bool, &'a K, Duration)>,
) -> Vec<K> {
    let mut web: Vec<_> = samples.filter(|(http, _, _)| *http).collect();
    web.sort_by_key(|(_, _, latency)| *latency);
    web.into_iter().map(|(_, url, _)| url.clone()).collect()
}

/// Why the remote actor is considering another traversal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trigger {
    /// QUIC announced an address or a connection was added.
    Update,
    /// Secondary interfaces have become eligible.
    Expand,
    /// A coalescing deadline elapsed.
    Due,
    /// Infrequent opportunity to upgrade a relayed connection.
    Periodic,
    /// A major network change invalidated the previous attempt.
    Network,
}

/// One outstanding deadline per remote actor, never a timer per address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    /// Do nothing to an in-flight round.
    Skip,
    /// Collect further updates before considering one round.
    After(Duration),
    /// Submit one complete set to NOQ.
    Start,
}

/// A new NOQ round cancels all probes in the previous one. Give the
/// current round time to finish. A send-only round with no remote targets
/// must not delay the first opportunity to actually probe the peer.
pub fn next_round(
    trigger: Trigger,
    elapsed: Option<Duration>,
    added: bool,
    empty: bool,
    first_targets: bool,
) -> Decision {
    use Decision::*;
    use Trigger::*;
    const COOLDOWN: Duration = Duration::from_secs(5);
    const BATCH: Duration = Duration::from_millis(50);
    if trigger == Network {
        return Start;
    }
    if let Some(age) = elapsed {
        if trigger == Periodic {
            return if age >= COOLDOWN { Start } else { Skip };
        }
        if !added {
            return Skip;
        }
        if !first_targets && age < COOLDOWN {
            return After((COOLDOWN - age).max(BATCH));
        }
    }
    match trigger {
        Update if empty => After(Duration::from_millis(600)),
        Update => After(BATCH),
        Expand => After(Duration::from_millis(250)),
        Due | Periodic | Network => Start,
    }
}
