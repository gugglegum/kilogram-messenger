//! A single reverse QNT opportunity for an authenticated incoming conversation.
//! NOQ only starts rounds on clients. An auxiliary connection in the opposite
//! direction changes that role without moving any application stream.
use super::*;
use futures_core::Stream;
use iroh::{
    EndpointAddr, TransportAddr,
    endpoint::{Side, WeakConnectionHandle},
};
use std::{future::poll_fn, pin::Pin};
use tokio::time::{sleep, timeout};

fn opportunity(rtt: Duration) -> Duration {
    // Let the first client announce addresses, issue REACH_OUT and hear
    // the peer's probes. Even a loopback relay is faster than QNT's first
    // retries. NOQ 1.7 uses initial RTT / 10 with exponential backoff.
    let first_burst = (Duration::from_millis(333) / 10) * 32;
    first_burst.max(rtt.saturating_mul(4))
}

#[test]
fn direct_reciprocal_scales_with_relay_latency() {
    let ms = Duration::from_millis;
    assert!(opportunity(ms(2)) >= ms(1000));
    assert!(opportunity(ms(500)) > opportunity(ms(20)));
    assert_eq!(opportunity(ms(1600)), opportunity(ms(800)) * 2);
}

fn relay(c: &Connection, network: Network) -> Option<(iroh::RelayUrl, Duration)> {
    if c.side() != Side::Server || c.close_reason().is_some() || !network.uses_relay() {
        return None;
    }
    let paths = c.paths();
    let path = paths.iter().find(|p| p.is_selected())?;
    let TransportAddr::Relay(url) = path.remote_addr() else {
        return None;
    };
    transport::relay_allowed(network, url).then(|| (url.clone(), path.stats().rtt))
}

// Subscribe before checking the selection. Don't retain a strong handle to
// the conversation or keep the extra connection after the original upgrades.
async fn changed(link: &WeakConnectionHandle, network: Network) {
    let Some(mut events) = link.upgrade().map(|c| c.path_events()) else {
        return;
    };
    while link.upgrade().is_some_and(|c| relay(&c, network).is_some()) {
        if poll_fn(|cx| Pin::new(&mut events).poll_next(cx))
            .await
            .is_none()
        {
            break;
        }
    }
}

pub(super) async fn probe(
    ep: &Endpoint,
    link: WeakConnectionHandle,
    network: Network,
    crossed: bool,
    started: Option<tokio::sync::oneshot::Sender<Duration>>,
    mut trace: impl FnMut(&'static str),
) {
    let Some((_, rtt)) = link.upgrade().and_then(|c| relay(&c, network)) else {
        return;
    };
    let attempt = async {
        let start = tokio::time::Instant::now();
        let grace = opportunity(rtt);
        sleep(grace).await;
        // A slower relay may have become apparent after the first sample.
        // Extend once. Never poll a relayed or idle conversation.
        let (_, fresh) = link.upgrade().and_then(|c| relay(&c, network))?;
        if opportunity(fresh) > grace {
            tokio::time::sleep_until(start + opportunity(fresh)).await;
        }
        // A crossed greeting already supplied the other QUIC client.
        // Still give both normal punch rounds their RTT-dependent grace.
        if crossed {
            return None;
        }
        let (target, alpn) = {
            let c = link.upgrade()?;
            let (url, sampled) = relay(&c, network)?;
            let s = c.stats();
            if s.frame_rx.reach_out == 0
                || s.frame_tx.path_challenge == 0
                || s.frame_tx.add_address == 0
            {
                trace("reciprocal_no_round");
                return None;
            }
            if let Some(tx) = started {
                let _ = tx.send(opportunity(sampled));
            }
            (
                EndpointAddr::from_parts(c.remote_id(), [TransportAddr::Relay(url)]),
                c.alpn().to_vec(),
            )
        };
        trace("reciprocal_start");
        let retry = async {
            let Ok(aux) = ep.connect(target, &alpn).await else {
                trace("reciprocal_failed");
                return;
            };
            // No streams, greetings or further callbacks on this connection.
            // Iroh shares validated paths across connections to the same ID.
            trace("reciprocal_connected");
            let _ = aux.closed().await;
        };
        if timeout(transport::WAIT, retry).await.is_err() {
            trace("reciprocal_expired");
        }
        Some(())
    };
    tokio::select! {
        biased;
        _=changed(&link,network)=>{},
        _=attempt=>{},
    }
}
