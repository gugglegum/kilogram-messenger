//! Passive, opt-in field observations. Never serialize a packet, an error
//! string, a connection ID, a peer key, an invitation or a network address.
//! The GUI independently validates the closed vocabulary and numeric fields.
use super::{Connection, Endpoint, Id, Instant};
use iroh::{TransportAddr, Watcher, endpoint::ConnectionError};
use std::{
    fmt::Write,
    hash::{BuildHasher, RandomState},
    net::SocketAddr,
    sync::atomic::{AtomicU64, Ordering},
};

struct Session {
    start: Instant,
    aliases: RandomState,
    output: Box<dyn Fn(&str)>,
}

impl Session {
    fn new(output: impl Fn(&str) + 'static) -> Self {
        Self {
            start: Instant::now(),
            aliases: RandomState::new(),
            output: Box::new(output),
        }
    }
}

thread_local! {
    static SESSION: std::cell::RefCell<Option<Session>> = std::cell::RefCell::new(
        (std::env::var_os("KILOGRAM_FIELD_LOG").as_deref() == Some(std::ffi::OsStr::new("1")))
        .then(|| Session::new(|line| {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "{line}");
        }))
    );
}

/// Run one single-threaded Direct owner with a scoped, numeric diagnostic
/// stream. No process-wide environment changes or shared profile aliases.
pub fn with_diagnostics<T>(output: impl Fn(&str) + 'static, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<Session>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SESSION.set(self.0.take());
        }
    }
    let _reset = Restore(SESSION.replace(Some(Session::new(output))));
    run()
}

pub(super) fn enabled() -> bool {
    SESSION.with_borrow(Option::is_some)
}

#[derive(Clone, Copy, Default)]
pub(super) struct Trace {
    peer: u64,
    trial: u64,
}

impl Trace {
    pub fn peer(scope: &Id) -> Self {
        Self {
            peer: SESSION.with_borrow(|slot| {
                slot.as_ref()
                    .map_or(0, |s| s.aliases.hash_one(scope).max(1))
            }),
            trial: 0,
        }
    }

    pub fn trial(scope: &Id) -> Self {
        static TRIAL: AtomicU64 = AtomicU64::new(1);
        Self {
            trial: TRIAL.fetch_add(1, Ordering::Relaxed),
            ..Self::peer(scope)
        }
    }

    pub fn mark(self, tag: &'static str) {
        self.record(tag, &[]);
    }

    pub fn record(self, tag: &'static str, numbers: &[u64]) {
        SESSION.with_borrow(|slot| {
            let Some(s) = slot else { return };
            let mut line = format!(
                "kgd {} {} {} {tag}",
                s.start.elapsed().as_millis(),
                self.peer,
                self.trial
            );
            for n in numbers {
                let _ = write!(line, " {n}");
            }
            (s.output)(&line);
        });
    }

    pub fn closed(self, reason: &ConnectionError) {
        self.mark(match reason {
            _ if super::pool::released(reason) => "end_idle",
            ConnectionError::TimedOut => "end_timeout",
            ConnectionError::LocallyClosed => "end_local",
            ConnectionError::ApplicationClosed(_) => "end_peer",
            ConnectionError::Reset => "end_reset",
            ConnectionError::TransportError(_) => "end_transport",
            ConnectionError::ConnectionClosed(_) => "end_remote_transport",
            ConnectionError::VersionMismatch => "end_version",
            ConnectionError::CidsExhausted => "end_cids",
        });
    }

    pub fn connection(self, link: &Connection) {
        if !enabled() {
            return;
        }
        let paths = link.paths();
        if let Some(p) = paths.iter().find(|p| p.is_selected()) {
            let (kind, region) = match p.remote_addr() {
                TransportAddr::Ip(SocketAddr::V4(a)) if super::mapping::public(*a.ip()) => {
                    ("ipv4_public", 0)
                }
                TransportAddr::Ip(SocketAddr::V4(_)) => ("ipv4_local", 0),
                TransportAddr::Ip(SocketAddr::V6(a)) if a.ip().segments()[0] & 0xe000 == 0x2000 => {
                    ("ipv6_global", 0)
                }
                TransportAddr::Ip(SocketAddr::V6(_)) => ("ipv6_local", 0),
                TransportAddr::Relay(url) => ("via_relay", region(url)),
                _ => ("no_path", 0),
            };
            let stat = p.stats();
            self.record(
                kind,
                &[
                    (link.side() == iroh::endpoint::Side::Server).into(),
                    region,
                    stat.rtt.as_millis() as u64,
                    stat.lost_packets,
                    stat.udp_tx.datagrams,
                    stat.udp_rx.datagrams,
                ],
            );
        }
        let s = link.stats();
        let (tx, rx) = (s.frame_tx, s.frame_rx);
        self.record(
            "quic",
            &[
                tx.add_address,
                rx.add_address,
                tx.reach_out,
                rx.reach_out,
                tx.path_challenge,
                rx.path_challenge,
                tx.path_response,
                rx.path_response,
                s.lost_packets,
            ],
        );
    }

    // Sample existing Iroh data at changes of state. No periodic wakeups,
    // extra STUN probes or connection handles survive this function.
    pub fn network(self, ep: &Endpoint) {
        if !enabled() {
            return;
        }
        let addresses = ep.addr();
        if let Some(r) = ep.net_report().get() {
            self.record(
                "network",
                &[
                    r.udp_v4.into(),
                    r.udp_v6.into(),
                    r.mapping_varies_by_dest_ipv4.map_or(2, u64::from),
                    r.mapping_varies_by_dest_ipv6.map_or(2, u64::from),
                    r.global_v4.is_some().into(),
                    r.global_v6.is_some().into(),
                    r.stun_v4.is_some().into(),
                    r.global_v4
                        .is_some_and(|a| addresses.ip_addrs().any(|b| *b == SocketAddr::V4(a)))
                        .into(),
                    r.stun_v4
                        .is_some_and(|a| addresses.ip_addrs().any(|b| *b == SocketAddr::V4(a)))
                        .into(),
                    r.preferred_relay.as_ref().map_or(0, region),
                ],
            );
        } else {
            self.mark("no_report");
        }
        for home in ep.home_relay_status().get().iter().take(4) {
            self.record(
                "home",
                &[
                    region(home.url()),
                    home.is_connected().into(),
                    home.last_error().is_some().into(),
                ],
            );
        }
        let m = &ep.metrics().net_report;
        self.record(
            "qad",
            &[
                m.qad4_started.get(),
                m.qad4_ok.get(),
                m.qad4_timeout.get(),
                m.qad4_resolve.get(),
                m.qad4_quic.get(),
                m.qad4_empty.get(),
                m.qad4_found.get(),
                m.qad4_lost.get(),
                m.qad6_no_route.get(),
            ],
        );
        self.record(
            "stun",
            &[
                m.stun4_checks.get(),
                m.stun4_replies.get(),
                m.stun4_agreed.get(),
                m.stun4_same_network.get(),
                m.stun4_diff_ip.get(),
                m.stun4_diff_port.get(),
                m.stun4_diff_both.get(),
                m.stun4_rechecks.get(),
                m.stun4_recovered.get(),
            ],
        );
        let m = &ep.metrics().socket;
        self.record("relay_health", &[m.relay_ping_timeouts.get()]);
        self.record(
            "relay",
            &[
                m.relay_conns_success.get(),
                m.relay_conns_failed.get(),
                m.relay_conns_closed.get(),
                m.relay_conns_ratelimited.get(),
                m.relay_home_change.get(),
            ],
        );
        self.record(
            "punch",
            &[
                m.holepunch_attempts.get(),
                m.holepunch_started.get(),
                m.holepunch_targets.get(),
                m.holepunch_direct_skip.get(),
                m.holepunch_deferred.get(),
                m.holepunch_no_local.get(),
                m.holepunch_lookup_error.get(),
                m.holepunch_no_addresses.get(),
                m.holepunch_refused.get(),
            ],
        );
    }
}

pub(super) fn region(url: &iroh::RelayUrl) -> u64 {
    match url.host_str().unwrap_or_default().trim_end_matches('.') {
        "euc1-1.relay.n0.iroh.link" => 1,
        "use1-1.relay.n0.iroh.link" => 2,
        "usw1-1.relay.n0.iroh.link" => 3,
        "aps1-1.relay.n0.iroh.link" => 4,
        _ => 5,
    }
}

// Exclude chat contents, editor activity and raw packet observations.
pub(super) fn system(tag: &str) {
    if !enabled() {
        return;
    }
    // Canonical static values only; debug trace labels may contain dynamic text.
    const PHASES: &[&str] = &[
        "start_online",
        "start_offline",
        "network_down",
        "network_available",
        "network_replaced",
        "network_moved",
        "network_gateway",
        "network_profile",
        "transport_binding",
        "transport_bound",
        "transport_closing",
        "transport_closed",
        "discard_previous_path",
        "bind_retry",
        "relay_ready",
        "recent_direct_hint",
        "incoming_handshake_deadline",
        "incoming_handshake_error",
        "incoming_connected",
        "join_parallel",
        "join_alternative",
        "relay_redial",
        "fresh_handshake",
        "greeting_yielded",
        "greeting_parallel",
        "greeting_stalled",
        "greeting_relay_ready",
        "greeting_fallback",
        "greeting_fallback_reply",
        "greeting_fallback_failed",
        "peer_stalled",
        "standby_dial",
        "standby_failed",
        "standby_selected",
        "probe_reverse",
        "probe_reverse_reply",
        "probe_retry",
        "last_path_lost",
        "chat_idle_release",
        "mapping_same_port",
        "mapping_new_port",
        "mapping_stopped",
        "close_begin",
        "close_local_begin",
        "close_receipt_timeout",
        "close_mapping_begin",
        "close_endpoint_begin",
        "close_drain_expired",
        "close_endpoint_done",
        "close_profile_done",
    ];
    if let Some(&known) = PHASES.iter().find(|&&known| known == tag) {
        Trace::default().mark(known);
    }
}
