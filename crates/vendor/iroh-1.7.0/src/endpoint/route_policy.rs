//! Pure decisions shared by the Internet transport and its offline checks.
use n0_future::time::Instant;
use std::time::Duration;

/// One race for a mixed QUIC Initial. Never delay a sole relay, an IP,
/// or all relays at once. A slow copy remains available if it turns out
/// to be the only way to reach this particular peer.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum InitialRank {
    /// No current evidence of a fault.
    Normal,
    /// The peer has not answered any stream on this open connection yet.
    Unanswered,
    /// The local relay actor recently lost its underlying connection.
    Backoff,
}

impl InitialRank {
    /// Grant alternatives a head start, within the existing send timeout.
    pub fn delay(self, best: Self) -> Duration {
        if self > best {
            Duration::from_millis(650)
        } else {
            Duration::ZERO
        }
    }
}

/// Candidate quality only. Neither an identity check nor a routing decision.
pub(crate) fn public_v4(ip: std::net::Ipv4Addr) -> bool {
    let [x, y, z, _] = ip.octets();
    x > 0
        && x < 224
        && !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_documentation()
        && !(x == 100 && (64..=127).contains(&y))
        && !(x == 198 && (18..=19).contains(&y))
        && !(x == 192 && ((y == 0 && z == 0) || (y == 88 && z == 99)))
}

/// Record the first public candidate per family and side in submitted rounds.
/// A withdrawal, reannouncement or port change must not bypass cooldown again.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Discovery(u8);

impl Discovery {
    /// Include these candidates, retaining previously observed families.
    pub fn including<'a>(
        mut self,
        local: impl Iterator<Item = &'a std::net::SocketAddr>,
        remote: impl Iterator<Item = &'a std::net::SocketAddr>,
    ) -> Self {
        let family = |addr: &std::net::SocketAddr| match addr.ip().to_canonical() {
            std::net::IpAddr::V4(ip) if public_v4(ip) => 1,
            std::net::IpAddr::V6(ip) => {
                let [a, b, ..] = ip.segments();
                if a >> 13 == 1 && (a, b) != (0x2001, 0xdb8) && (a, b >> 12) != (0x3fff, 0) {
                    2
                } else {
                    0
                }
            }
            _ => 0,
        };
        for addr in local {
            self.0 |= family(addr);
        }
        for addr in remote {
            self.0 |= family(addr) << 2;
        }
        self
    }
}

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
/// Also allow a first public candidate after a LAN-only round.
pub fn next_round(
    trigger: Trigger,
    elapsed: Option<Duration>,
    added: bool,
    empty: bool,
    first_opportunity: bool,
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
        if !first_opportunity && age < COOLDOWN {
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
