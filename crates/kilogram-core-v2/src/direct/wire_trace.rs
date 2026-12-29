//! Bounded field observations only for the explicit debug trace profile.
//! Never record endpoints, packet payloads, persistent IDs or relay URLs.
use super::{Connection, phase, trace_start};
use iroh::{RelayUrl, TransportAddr};
use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::mpsc;

type Mark = (u128, &'static str, &'static str, usize);
static WIRE: OnceLock<mpsc::Sender<Mark>> = OnceLock::new();

fn region(url: &RelayUrl) -> &'static str {
    match url.host_str().unwrap_or_default().trim_end_matches('.') {
        "euc1-1.relay.n0.iroh.link" => "eu",
        "use1-1.relay.n0.iroh.link" => "east",
        "usw1-1.relay.n0.iroh.link" => "west",
        "aps1-1.relay.n0.iroh.link" => "asia",
        _ => "other",
    }
}

fn record(url: &RelayUrl, label: &'static str, value: usize) {
    let (Some(tx), Some(origin)) = (WIRE.get(), trace_start()) else {
        return;
    };
    // Length bucket in 32-byte units. Control events have no datagram size.
    let size = match label {
        "write" | "rx" | "queue" | "read" => value.div_ceil(32),
        "up" | "home" | "drop" | "closed" | "dial_err" | "ping_timeout" | "defer" | "flush"
        | "early" | "listen" | "limited" | "ping" | "pong" => 0,
        _ => return,
    };
    let _ = tx.try_send((origin.elapsed().as_millis(), region(url), label, size));
}

pub(super) fn start() {
    if trace_start().is_none() {
        return;
    }
    let (tx, mut rx) = mpsc::channel(512);
    if WIRE.set(tx).is_err() || iroh::endpoint::RELAY_OBSERVER.set(record).is_err() {
        return;
    }
    // The inline relay observer must never issue I/O or call the endpoint.
    tokio::spawn(async move {
        use std::io::Write;
        for _ in 0..1800 {
            let Some((ms, place, label, size)) = rx.recv().await else {
                return;
            };
            let _ = writeln!(
                std::io::stderr(),
                "handover {ms} wire_{place}_{label}_{size}"
            );
        }
        phase("wire_limit");
    });
}

pub(super) fn watch(conn: &Connection) {
    if WIRE.get().is_none() {
        return;
    }
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    if n >= 12 {
        return;
    }
    let side = if conn.side() == iroh::endpoint::Side::Client {
        "c"
    } else {
        "s"
    };
    let weak = conn.weak_handle();
    tokio::spawn(async move {
        let start = tokio::time::Instant::now();
        let mut previous = None;
        for ms in [
            0, 60, 200, 400, 750, 1100, 1400, 1800, 2300, 2800, 3400, 3900, 4400, 4900, 5150, 5400,
            5800, 6400, 7200, 8000, 10000,
        ] {
            tokio::time::sleep_until(start + std::time::Duration::from_millis(ms)).await;
            let Some(c) = weak.upgrade().filter(|v| v.close_reason().is_none()) else {
                phase(&format!("quic_{side}{n}_closed"));
                return;
            };
            let path = c
                .paths()
                .iter()
                .find(|p| p.is_selected())
                .map(|p| match p.remote_addr() {
                    TransportAddr::Relay(url) => region(url),
                    TransportAddr::Ip(_) => "ip",
                    _ => "other",
                })
                .unwrap_or("none");
            let stats = c.stats();
            let tx = stats.frame_tx;
            let rx = stats.frame_rx;
            let stream = [
                tx.stream,
                rx.stream,
                stats.udp_tx.datagrams,
                stats.udp_rx.datagrams,
                stats.lost_packets,
            ];
            let traversal = [
                tx.add_address,
                rx.add_address,
                tx.reach_out,
                rx.reach_out,
                tx.path_challenge,
                rx.path_challenge,
                tx.path_response,
                rx.path_response,
            ];
            if previous != Some((path, stream, traversal)) {
                for (kind, counters) in [("io", &stream[..]), ("nat", &traversal[..])] {
                    use std::fmt::Write;
                    let mut tag = format!("quic_{side}{n}_{path}_{kind}");
                    for v in counters {
                        let _ = write!(tag, "_{}", v.min(&999));
                    }
                    phase(&tag);
                }
                previous = Some((path, stream, traversal));
            }
            // No strong connection handle survives this iteration.
        }
    });
}
