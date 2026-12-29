//! Opt-in two-machine transport check. No profile, saved keys, address arguments,
//! gateway mappings or chat protocol. Exchange the temporary public IDs over
//! a trusted channel before allowing the first handshake.
use super::*;
use iroh::{EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey, TransportAddr, Watcher};
use serde_json::json;
use std::{
    io::{BufRead, Read, Write},
    net::SocketAddr,
};
use tokio::time::{sleep_until, timeout};

mod direction;
mod lan6;
pub use lan6::lan6;
mod stun;
mod timeline;

const CHECK: &[u8] = b"kilogram/direct/v2/path-check/2";
const WAIT: Duration = Duration::from_secs(10);
const STAGES: [&str; 5] = ["home", "known_home", "known_external", "mobile", "back"];

fn secret() -> Result<SecretKey> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes).map_err(|_| anyhow::anyhow!("random unavailable"))?;
    Ok(SecretKey::from_bytes(&bytes))
}

fn emit(value: serde_json::Value) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{value}")?;
    out.flush()?;
    Ok(())
}

fn region(url: &RelayUrl) -> &'static str {
    match url.host_str().unwrap_or_default().trim_end_matches('.') {
        "euc1-1.relay.n0.iroh.link" => "euc1",
        "use1-1.relay.n0.iroh.link" => "use1",
        "usw1-1.relay.n0.iroh.link" => "usw1",
        "aps1-1.relay.n0.iroh.link" => "aps1",
        _ => "other",
    }
}

// Every label refers to the production map shipped in this build. Never
// accept arbitrary hostnames or URLs from the diagnostic controller.
fn relay_only(label: &str) -> Result<RelayMode> {
    let mode = Network::internet().relay_mode();
    if label == "auto" {
        return Ok(mode);
    }
    let url = mode
        .relay_map()
        .urls::<Vec<_>>()
        .into_iter()
        .find(|url| label != "other" && region(url) == label)
        .context("unknown relay")?;
    Ok(RelayMode::custom([url]))
}

#[test]
fn direct_idle_recheck_requires_fresh_binding() {
    use iroh::endpoint::route_policy::idle_recheck;
    let m = Some(std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, 12345));
    for (idle, skipped, epoch, observed, fresh, addr) in [
        (false, false, Some(1), Some(1), true, m),
        (true, true, Some(1), Some(1), true, m),
        (true, false, Some(2), Some(1), true, m),
        (true, false, None, None, true, m),
        (true, false, Some(1), Some(1), false, m),
        (true, false, Some(1), Some(1), true, None),
    ] {
        assert_eq!(
            idle_recheck(idle, skipped, epoch, observed, fresh, addr),
            None
        );
    }
    assert_eq!(idle_recheck(true, false, Some(1), Some(1), true, m), m);
}

#[test]
fn direct_relay_comparable_web_probes() {
    use iroh::endpoint::route_policy::web_order;
    let ms = Duration::from_millis;
    let (eu, us, east) = ("euc1", "usw1", "use1");
    // Two QAD samples used to win against the complete HTTPS requests.
    let traces = [
        (false, &us, ms(206)),
        (false, &east, ms(287)),
        (true, &us, ms(880)),
        (true, &eu, ms(341)),
    ];
    assert_eq!(web_order(traces.into_iter()), [eu, us]);
    assert!(web_order(traces.into_iter().take(2)).is_empty());
    assert_eq!(
        web_order([(true, &eu, ms(800)), (true, &us, ms(200))].into_iter()),
        [us, eu]
    );
}

#[test]
fn direct_relay_watch_on_demand() -> Result<()> {
    use super::transport::RelayRetries;
    use iroh::endpoint::route_policy::RelayWatch;
    let a = "https://a.invalid".parse::<iroh::RelayUrl>()?;
    let b = "https://b.invalid".parse::<iroh::RelayUrl>()?;
    let c = "https://c.invalid".parse::<iroh::RelayUrl>()?;
    let d = "https://d.invalid".parse::<iroh::RelayUrl>()?;
    let all = [&a, &b, &c, &d];
    let mut limited = RelayRetries::new(all.into_iter(), Some(&a));
    assert!(!limited.lost(&a));
    assert!(limited.lost(&b));
    assert!(!limited.lost(&b));
    assert!(limited.lost(&c));
    assert!(!limited.lost(&d));
    let mut full = RelayRetries::new(all.into_iter(), None);
    assert!(full.lost(&a));
    assert!(!full.lost(&b));
    assert!(full.lost(&c));
    assert!(!full.lost(&d));
    let mut watch = RelayWatch::default();
    let start = tokio::time::Instant::now();
    let ms = Duration::from_millis;
    watch.wrote(start, true, false, ms(1000));
    assert!(watch.deadline().is_none());
    watch.wrote(start + ms(549), true, false, ms(1000));
    watch.wrote(start + ms(564), true, true, ms(1000));
    assert_eq!(watch.deadline(), Some(start + ms(1000)));
    assert!(!watch.expect_retry(start + ms(1000)));
    assert!(!watch.received(None));
    assert!(watch.deadline().is_none());
    watch.wrote(start + ms(2000), false, true, ms(500));
    watch.wrote(start + ms(2001), false, true, ms(500));
    assert!(watch.deadline().is_none());
    watch.wrote(start + ms(3200), false, true, ms(500));
    assert_eq!(watch.deadline(), Some(start + ms(3000)));
    assert!(!watch.expect_retry(start + ms(3200)));
    watch.sent([1; 8]);
    assert!(!watch.received(Some([2; 8])));
    assert!(!watch.received(None));
    watch.wrote(start + ms(3300), true, true, ms(500));
    watch.wrote(start + ms(3500), true, false, ms(500));
    assert!(watch.pending() && watch.deadline().is_none());
    assert!(watch.received(Some([1; 8])));
    assert!(!watch.pending() && watch.deadline().is_none());
    // A reply already large enough for an Initial does not wait for a
    // QUIC retransmit. Keep the measured budget even on a slow route.
    for budget in [ms(500), ms(1750)] {
        watch.wrote(start, true, true, budget);
        assert_eq!(watch.deadline(), Some(start + budget));
        watch.wrote(start + ms(7), true, true, ms(500));
        assert_eq!(watch.deadline(), Some(start + budget));
        assert!(!watch.expect_retry(start + budget - ms(1)));
        assert!(watch.expect_retry(start + budget));
        assert!(!watch.received(None));
        assert!(watch.deadline().is_none());
        assert!(!watch.expect_retry(start + budget));
    }
    watch.wrote(start, true, true, ms(500));
    watch.sent([3; 8]);
    assert!(!watch.expect_retry(start + ms(500)));
    Ok(())
}

#[test]
fn direct_traversal_coalesces_new_addresses() -> Result<()> {
    use iroh::endpoint::route_policy::{Decision::*, Discovery, Trigger::*, next_round};
    let ms = Duration::from_millis;
    let lan = [
        "192.168.1.1:1234".parse::<SocketAddr>()?,
        "100.64.1.1:1234".parse()?,
        "[fd00::1]:2345".parse()?,
        "[fe80::1]:1234".parse()?,
    ];
    let public = ["1.1.1.1:1234".parse::<SocketAddr>()?];
    let changed = ["[::ffff:1.1.1.1]:4321".parse::<SocketAddr>()?];
    let v6 = ["[2606:4700::1]:1234".parse::<SocketAddr>()?];
    let start = Discovery::default().including(lan.iter(), lan.iter());
    assert_eq!(start, Discovery::default());
    let remote = start.including(lan.iter(), public.iter());
    assert_ne!(remote, start);
    let both = remote.including(public.iter(), public.iter());
    assert_ne!(both, remote);
    assert_eq!(both.including(lan.iter(), lan.iter()), both);
    assert_eq!(both.including(changed.iter(), changed.iter()), both);
    assert_ne!(both.including(v6.iter(), lan.iter()), both);
    assert_ne!(both.including(lan.iter(), v6.iter()), both);
    assert_eq!(next_round(Update, None, true, true, false), After(ms(600)));
    assert_eq!(next_round(Due, None, true, true, false), Start);
    // Send-only REACH_OUT must not postpone the first real target.
    assert_eq!(
        next_round(Update, Some(ms(100)), true, false, true),
        After(ms(50))
    );
    assert_eq!(next_round(Due, Some(ms(150)), true, false, true), Start);
    for elapsed in [20, 100, 150, 300, 3500] {
        assert_eq!(
            next_round(Update, Some(ms(elapsed)), true, false, false),
            After(ms(5000 - elapsed))
        );
    }
    assert_eq!(
        next_round(Expand, Some(ms(4800)), true, false, false),
        After(ms(200))
    );
    assert_eq!(next_round(Due, Some(ms(5000)), true, false, false), Start);
    assert_eq!(next_round(Due, Some(ms(5000)), false, false, false), Skip);
    assert_eq!(next_round(Periodic, Some(ms(40)), true, false, false), Skip);
    assert_eq!(
        next_round(Periodic, Some(ms(60000)), false, false, false),
        Start
    );
    assert_eq!(
        next_round(Network, Some(ms(40)), false, false, false),
        Start
    );
    Ok(())
}

#[test]
fn direct_relay_labels_pin_only_builtin_relays() -> Result<()> {
    let map = relay_only("auto")?.relay_map();
    ensure!(map.urls::<Vec<_>>().len() == 4);
    for label in ["euc1", "use1", "usw1", "aps1"] {
        let urls = relay_only(label)?.relay_map().urls::<Vec<_>>();
        ensure!(urls.len() == 1 && map.contains(&urls[0]) && region(&urls[0]) == label);
    }
    for bad in ["", "other", "https://example.com", "127.0.0.1"] {
        ensure!(relay_only(bad).is_err());
    }
    Ok(())
}

pub fn run(role: &str, relay: Option<&str>) -> Result<()> {
    session(role, relay, false)
}

pub fn direction_check(role: &str) -> Result<()> {
    session(role, None, true)
}

fn session(role: &str, relay: Option<&str>, directions: bool) -> Result<()> {
    ensure!(matches!(role, "listen" | "dial"), "bad role");
    let forced = relay.map(relay_only).transpose()?;
    let listener = role == "listen";
    if !directions {
        timeline::enable();
    }
    let pc_keys = if directions { 3 } else { 1 };
    // Link checks have one pinned listener and a fresh identity per dial.
    // Direction checks use one control and two data identities on the PC,
    // three control identities (home/mobile/back) and two data on the laptop.
    let keys: Vec<_> = (0..if listener { pc_keys } else { STAGES.len() })
        .map(|_| secret())
        .collect::<Result<_>>()?;
    let ids: Vec<_> = keys.iter().map(|k| encode(k.public().as_bytes())).collect();
    emit(json!({"ids":ids}))?;
    let (tx, mut rx) = mpsc::channel(4);
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        loop {
            let mut line = String::new();
            if !matches!(input.by_ref().take(513).read_line(&mut line), Ok(1..=512))
                || tx.blocking_send(line.trim().to_owned()).is_err()
            {
                break;
            }
        }
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    // The Windows executable has a 1 MiB main stack. Do not copy the
    // largest diagnostic state through both block_on and Timeout.
    runtime.block_on(async move {
        timeout(
            Duration::from_secs(1800),
            Box::pin(async move {
                let line = rx.recv().await.context("missing peer")?;
                let peers: Vec<_> = line
                    .split_ascii_whitespace()
                    .map(|s| Ok(EndpointId::from_bytes(&parse::<32>(s)?)?))
                    .collect::<Result<_>>()?;
                ensure!(
                    peers.len() == if listener { STAGES.len() } else { pc_keys },
                    "wrong peer count"
                );
                if directions {
                    for (i, peer) in peers.iter().enumerate() {
                        ensure!(!peers[..i].contains(peer), "duplicate peer");
                    }
                    Box::pin(direction::run(listener, keys, peers, rx)).await
                } else if listener {
                    Box::pin(listen(keys[0].clone(), peers, rx, forced)).await
                } else {
                    Box::pin(dial(keys, peers[0], rx, forced)).await
                }
            }),
        )
        .await?
    })
}

fn discovery(ep: &Endpoint) -> serde_json::Value {
    let m = &ep.metrics().net_report;
    json!({
        "full":m.reports_full.get(), "live_empty":m.qad4_empty.get(), "reuse4":m.qad4_reused.get(),
        "closed4":m.qad4_closed.get(), "started4":m.qad4_started.get(), "ok4":m.qad4_ok.get(),
        "dial4":m.qad4_dial.get(),"connected4":m.qad4_connected.get(),
        "timeout4":m.qad4_timeout.get(), "resolve4":m.qad4_resolve.get(), "quic4":m.qad4_quic.get(),
        "other4":m.qad4_other.get(), "reuse6":m.qad6_reused.get(),"idle4":m.qad4_idle.get(),
        "stale4":m.qad4_unresponsive.get(), "stale6":m.qad6_unresponsive.get(),
        "deferred4":m.qad4_deferred.get(),
        "unroutable6":m.qad6_no_route.get(),
        "closed_ping":m.qad4_closed_ping.get(),"closed_tx":m.qad4_closed_tx.get(),"closed_rx":m.qad4_closed_rx.get(),
        "found":m.qad4_found.get(),"lost":m.qad4_lost.get(),
        "trials":m.qad4_refresh_started.get(),"promoted":m.qad4_refresh_ok.get(),"guard":m.qad4_refresh_skipped.get(),
        "trial_probes":m.qad4_refresh_probes.get(),
        "stun_checks":m.stun4_checks.get(),"stun_replies":m.stun4_replies.get(),
        "stun_agreed":m.stun4_agreed.get(),"stun_conflicts":m.stun4_conflicts.get(),
        "stun_split":{"same_network":m.stun4_same_network.get(),
            "ip":m.stun4_diff_ip.get(),"port":m.stun4_diff_port.get(),"both":m.stun4_diff_both.get(),
            "rechecks":m.stun4_rechecks.get(),"recovered":m.stun4_recovered.get(),
            "repeated":m.stun4_repeat_split.get()},
        "ip_change":m.qad4_ip_changes.get(),"port_change":m.qad4_port_changes.get()
    })
}

fn isolated<T>(task: impl Future<Output = Result<T>>) -> Result<T> {
    // Drop the executor and its socket-owning tasks before a same-port control.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(task)
}

/// One fresh Internet endpoint. No peer or profile, and no active probes
/// from the sampler. Exclude start and shutdown from the five-minute delta.
pub fn idle_check() -> Result<()> {
    isolated(async {
        timeline::enable();
        let (ep, _) = transport::bind(secret()?, Network::internet(), 0).await?;
        let result = sample_idle(&ep).await;
        ep.close().await;
        result
    })
}

async fn sample_idle(ep: &Endpoint) -> Result<()> {
    let start = Instant::now();
    let m = &ep.metrics().socket;
    let n = &ep.metrics().net_report;
    let minutes = if std::env::var("KILOGRAM_IDLE_TWO_CYCLES").as_deref() == Ok("1") {
        11
    } else {
        5
    };
    for seconds in std::iter::once(0).chain((0..=minutes).map(|i| 30 + 60 * i)) {
        sleep_until((start + Duration::from_secs(seconds)).into()).await;
        // Received STUN datagrams retain their byte lengths in the IP
        // counters. Only outgoing Binding requests bypass the QUIC sender.
        let sample = json!({
            "event":"idle", "at_ms":start.elapsed().as_millis(),
            "v4_tx":m.send_ipv4.get(), "v4_rx":m.recv_data_ipv4.get(),
            "v6_tx":m.send_ipv6.get(), "v6_rx":m.recv_data_ipv6.get(),
            "stun_tx":n.stun4_sent_bytes.get(),
            "relay_tx":m.send_relay.get(), "relay_rx":m.recv_data_relay.get(),
            "reports":n.reports.get(), "qad":discovery(ep),
            "relay_connections":m.relay_conns_success.get(),
            "online":ep.home_relay_status().get().iter().any(|s| s.is_connected())
        });
        timeline::drain("idle", "sample", start)?;
        emit(sample)?;
    }
    Ok(())
}

/// Observe normal discovery on one socket without peer traffic or a profile.
pub fn qad_check(compare: bool, refresh: bool) -> Result<()> {
    let (start, local, first) = isolated(async {
        let builder = transport::builder(secret()?, CHECK);
        let builder = if refresh {
            transport::internet(builder)
        } else {
            builder
        };
        let ep = builder
            .relay_mode(Network::internet().relay_mode())
            .bind()
            .await?;
        let start = Instant::now();
        let result = observe(&ep, start, compare, refresh).await;
        let local = ep.bound_sockets().into_iter().find(|a| a.is_ipv4());
        ep.close().await;
        Ok((start, local, result?))
    })?;
    if compare && let Some(local) = local {
        let rebound = isolated(stun::control(start, Some(local)))?;
        isolated(stun::rebind(local, first, rebound, start))?;
    }
    Ok(())
}

async fn observe(
    ep: &Endpoint,
    start: Instant,
    compare: bool,
    refresh: bool,
) -> Result<Option<std::net::SocketAddrV4>> {
    let mut report = ep.net_report();
    let mut first = report.get().and_then(|r| r.global_v4);
    let mut addr = ep.watch_addr();
    let comparison = async {
        if compare {
            stun::compare(ep, start).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::pin!(comparison);
    let mut done = false;
    let deadline = tokio::time::sleep(Duration::from_secs(if refresh { 125 } else { 92 }));
    let local = || ep.bound_sockets().into_iter().find(|a| a.is_ipv4());
    let original = local();
    let mut previous = None;
    let mut checked = None;
    tokio::pin!(deadline);
    snapshot(ep, "qad", start, None, "start")?;
    loop {
        let event = tokio::select! {
            _ = &mut deadline => break,
            result = &mut comparison, if !done => { result?; done = true; continue; }
            r = report.updated() => { r?; "report" }
            a = addr.updated() => { a?; "addresses" }
        };
        if first.is_none() {
            first = report.get().and_then(|r| r.global_v4);
        }
        snapshot(ep, "qad", start, None, event)?;
        let current = report.get().and_then(|r| r.global_v4);
        let statistics = &ep.metrics().net_report;
        let state = (statistics.qad4_refresh_ok.get(), statistics.qad4_lost.get());
        if refresh && event == "report" && state != (0, 0) && checked != Some(state) {
            checked = Some(state);
            stun::live(
                ep,
                start,
                current.or(previous).or(first),
                current.is_some(),
                original != local(),
            )
            .await?;
        }
        previous = current.or(previous);
    }
    if refresh && checked.is_none() {
        let current = report.get().and_then(|r| r.global_v4);
        stun::live(
            ep,
            start,
            current.or(first),
            current.is_some(),
            original != local(),
        )
        .await?;
    }
    snapshot(ep, "qad", start, None, "end")?;
    ensure!(done, "diagnostic comparison incomplete");
    Ok(first)
}

async fn gateway(stage: &str) -> Result<()> {
    // No local port is supplied. probe() only asks for service availability.
    let client = portmapper::Client::default();
    let value = match timeout(Duration::from_secs(6), client.probe()).await {
        Ok(Ok(Ok(p))) => json!({"pcp":p.pcp,"pmp":p.nat_pmp,"upnp":p.upnp}),
        Ok(Ok(Err(portmapper::ProbeError::NoGateway { .. }))) => json!({"error":"no_gateway"}),
        Ok(Ok(Err(portmapper::ProbeError::Ipv6Gateway { .. }))) => json!({"error":"v6_gateway"}),
        Err(_) => json!({"error":"timeout"}),
        _ => json!({"error":"probe_unavailable"}),
    };
    emit(json!({"stage":stage,"gateway":value}))
}

fn snapshot(
    ep: &Endpoint,
    stage: &str,
    at: Instant,
    conn: Option<&Connection>,
    kind: &str,
) -> Result<()> {
    timeline::drain(stage, kind, at)?;
    let m = &ep.metrics().socket;
    let addresses = ep.addr();
    let r = ep.net_report().get().map(|r| {
        let probes: Vec<_> = r
            .relay_latency
            .iter()
            .take(12)
            .map(|(kind, url, delay)| (region(url), kind.to_string(), delay.as_millis()))
            .collect();
        json!({
            "probes":probes,"preferred":r.preferred_relay.as_ref().map(region),
            "udp4":r.udp_v4,"udp6":r.udp_v6,
            "varies4":r.mapping_varies_by_dest_ipv4,"varies6":r.mapping_varies_by_dest_ipv6,
            "observed4":r.global_v4.is_some(),"observed6":r.global_v6.is_some(),
            "stun4":r.stun_v4.is_some(),
            "stun_listed":r.stun_v4.map(|a|addresses.ip_addrs().any(|b|*b==SocketAddr::V4(a))),
            "listed4":r.global_v4.map(|a|addresses.ip_addrs().any(|b|*b==SocketAddr::V4(a))),
        })
    });
    let path = conn.and_then(|c| {
        c.paths()
            .iter()
            .find(|p| p.is_selected())
            .map(|p| match p.remote_addr() {
                TransportAddr::Ip(a) if a.is_ipv4() => "ipv4",
                TransportAddr::Ip(_) => "ipv6",
                TransportAddr::Relay(_) => "relay",
                _ => "other",
            })
    });
    let private = conn.and_then(|c| {
        c.paths().iter().find_map(|p| match p.remote_addr() {
            TransportAddr::Ip(SocketAddr::V4(a)) if p.is_selected() => Some(a.ip().is_private()),
            _ => None,
        })
    });
    let home: Vec<_> = ep.home_relay_status().get().iter()
        .map(|s| json!({"region":region(s.url()),"online":s.is_connected(),"error":s.last_error().is_some()})).collect();
    let quic = conn.map(|c| {
        let s = c.stats();
        let selected = c.paths().iter().find(|p| p.is_selected()).map(|p| {
            let relay = match p.remote_addr() {
                TransportAddr::Relay(url) => Some(region(url)),
                _ => None,
            };
            let ps = p.stats();
            json!({"region":relay,"rtt_ms":ps.rtt.as_millis(),"lost":ps.lost_packets,
                "tx":ps.udp_tx.datagrams,"rx":ps.udp_rx.datagrams})
        });
        // Per connection, including ordinary path validation. An encoded
        // challenge is not proof of receipt or even of successful NIC output.
        let tx = s.frame_tx;
        let rx = s.frame_rx;
        json!({"tx":s.udp_tx.datagrams,"rx":s.udp_rx.datagrams,"lost":s.lost_packets,
            "frames":{"tx_add":tx.add_address,"rx_add":rx.add_address,
            "tx_remove":tx.remove_address,"rx_remove":rx.remove_address,
            "tx_reach":tx.reach_out,"rx_reach":rx.reach_out,
            "tx_challenge":tx.path_challenge,"rx_challenge":rx.path_challenge,
            "tx_response":tx.path_response,"rx_response":rx.path_response},
            "closed":c.close_reason().is_some(),"selected":selected})
    });
    emit(json!({
        "stage":stage,"ms":at.elapsed().as_millis(),"event":kind,"path":path,"report":r,
        "home":home,"quic":quic,
        "relay_open":conn.map(|c|c.paths().iter().any(|p|p.is_relay() && !p.is_selected())),
        "ws":{"up":m.relay_conns_success.get(),"fail":m.relay_conns_failed.get(),
            "down":m.relay_conns_closed.get(),"limit":m.relay_conns_ratelimited.get(),
            "changes":m.relay_home_change.get(),"tx":m.send_relay.get(),"rx":m.recv_data_relay.get()},
        "private4":private,
        "ips4":addresses.ip_addrs().filter(|a| a.is_ipv4()).count(),
        "ips6":addresses.ip_addrs().filter(|a| a.is_ipv6()).count(),
        "hp":m.holepunch_attempts.get(),"direct":m.paths_direct.get(),
        "punch":{"started":m.holepunch_started.get(),"targets":m.holepunch_targets.get(),
            "direct_skip":m.holepunch_direct_skip.get(),
            "deferred":m.holepunch_deferred.get(),"expanded":m.holepunch_expanded.get(),
            "no_local":m.holepunch_no_local.get(),"lookup_error":m.holepunch_lookup_error.get(),
            "no_addresses":m.holepunch_no_addresses.get(),"multipath":m.holepunch_multipath.get(),
            "refused":m.holepunch_refused.get(),
            "ipv4_tx_bytes":m.send_ipv4.get(),"ipv4_rx_bytes":m.recv_data_ipv4.get()},
        "relay":m.paths_relay.get(),"ever_direct":m.num_conns_direct.get(),
        "reports":ep.metrics().net_report.reports.get(), "qad":discovery(ep)
    }))
}

// A public hint is accepted only from the pinned test computer over QUIC.
// Never carry a LAN address to another network. Hints live only in this run.
fn external(a: &SocketAddr) -> bool {
    a.port() >= 1024
        && match a.ip() {
            std::net::IpAddr::V4(ip) => mapping::public(ip),
            std::net::IpAddr::V6(ip) => {
                ip.segments()[0] >> 13 == 1
                    && !ip.is_unicast_link_local()
                    && !ip.segments().starts_with(&[0x2001, 0xdb8])
            }
        }
}

#[test]
fn direct_public_hint_excludes_local_and_shared_space() -> Result<()> {
    for candidate in [
        "0.0.0.0:4000",
        "10.1.2.3:4000",
        "100.64.0.1:4000",
        "100.127.255.255:4000",
        "127.0.0.1:4000",
        "169.254.1.2:4000",
        "172.20.1.2:4000",
        "192.168.1.1:4000",
        "192.0.2.1:4000",
        "239.255.255.250:1900",
        "255.255.255.255:4000",
        "1.1.1.1:53",
        "[::1]:4000",
        "[fd00::1]:4000",
        "[fe80::1]:4000",
        "[::ffff:192.168.1.1]:4000",
        "[2001:db8::1]:4000",
    ] {
        ensure!(!external(&candidate.parse()?));
    }
    // Classification only. These literals never become dial targets.
    ensure!(external(&"1.1.1.1:4000".parse()?));
    ensure!(external(&"[2606:4700:4700::1111]:4000".parse()?));
    Ok(())
}

async fn serve(ep: &Endpoint, c: Connection, stage: &str, at: Instant) -> Result<()> {
    ensure!(c.alpn() == CHECK);
    snapshot(ep, stage, at, Some(&c), "accept")?;
    let mut receipts = JoinSet::new();
    for _ in 0..5 {
        let Ok((mut send, mut recv)) = c.accept_bi().await else {
            break;
        };
        timeout(WAIT, async {
            let request = recv.read_to_end(1).await?;
            ensure!(matches!(request.as_slice(), [1..=5]));
            let seq = request[0];
            emit(json!({"stage":stage,"event":"request","seq":seq,"ms":at.elapsed().as_millis()}))?;
            let (mut v4, mut v6) = (None, None);
            if matches!(stage, "home" | "mobile")
                && let Some(r) = ep.net_report().get()
            {
                let addresses = ep.addr();
                v4 = r
                    .global_v4
                    .or(r.stun_v4)
                    .map(SocketAddr::V4)
                    .filter(|a| addresses.ip_addrs().any(|b| b == a))
                    .filter(external);
                v6 = r
                    .global_v6
                    .map(SocketAddr::V6)
                    .filter(|a| addresses.ip_addrs().any(|b| b == a))
                    .filter(external);
            }
            let bytes = postcard::to_allocvec(&(seq, v4, v6))?;
            // A late request may arrive together with STOP_SENDING for its
            // reply. Keep the independent later streams under observation.
            if let Err(error) = send
                .write_all(&bytes)
                .await
                .and_then(|_| send.finish().map_err(Into::into))
            {
                let result = match error {
                    iroh::endpoint::WriteError::Stopped(_) => "peer_stopped",
                    iroh::endpoint::WriteError::ClosedStream => "stream_closed",
                    _ => "write_failed",
                };
                emit(json!({"stage":stage,"event":"transport","seq":seq,
                    "result":result,"ms":at.elapsed().as_millis()}))?;
                snapshot(ep, stage, at, Some(&c), "reply_failed")?;
                return Ok(());
            }
            snapshot(ep, stage, at, Some(&c), "reply")?;
            // Observe transport acknowledgment independently. Waiting here
            // would delay accepting the next stream if a reply went missing.
            let stage = stage.to_owned();
            receipts.spawn(async move {
                let result = match timeout(WAIT, send.stopped()).await {
                    Ok(Ok(None)) => "acked",
                    Ok(Ok(Some(_))) => "stopped",
                    Ok(Err(_)) => "lost",
                    Err(_) => "timeout",
                };
                emit(json!({"stage":stage,"event":"transport","seq":seq,
                    "result":result,"ms":at.elapsed().as_millis()}))
            });
            Ok::<_, anyhow::Error>(())
        })
        .await??;
    }
    while let Some(record) = receipts.join_next().await {
        record??;
    }
    Ok(())
}

async fn listen(
    key: SecretKey,
    peers: Vec<EndpointId>,
    mut rx: mpsc::Receiver<String>,
    forced: Option<RelayMode>,
) -> Result<()> {
    let builder = transport::builder(key, CHECK);
    let ep = match &forced {
        Some(mode) => builder.clear_ip_transports().relay_mode(mode.clone()),
        None => transport::internet(builder).relay_mode(Network::internet().relay_mode()),
    }
    .bind()
    .await?;
    let start = Instant::now();
    let mut jobs = JoinSet::new();
    if forced.is_none() {
        gateway("listen").await?;
    }
    let _ = timeout(WAIT, ep.online()).await;
    snapshot(&ep, "listen", start, None, "ready")?;
    loop {
        tokio::select! {
            _=rx.recv()=>break,
            entry=ep.accept(), if jobs.len()<6 =>{
                let entry=entry.context("closed")?;
                let ep=ep.clone();
                let peers=peers.clone();
                jobs.spawn(async move{
                    let c=match timeout(WAIT,async{entry.await}).await {
                        Ok(Ok(c)) => c,
                        Ok(Err(_)) => return snapshot(&ep,"listen",start,None,"handshake_error"),
                        Err(_) => return snapshot(&ep,"listen",start,None,"handshake_timeout"),
                    };
                    let i=peers.iter().position(|id|*id==c.remote_id()).context("unrecognised peer")?;
                    timeout(Duration::from_secs(95),serve(&ep,c,STAGES[i],start)).await?
                });
            }
            Some(done)=jobs.join_next(), if !jobs.is_empty()=>{
                if done?.is_err(){emit(json!({"event":"accept_error"}))?;}
            }
        }
    }
    jobs.shutdown().await;
    snapshot(&ep, "listen", start, None, "end")?;
    ep.close().await;
    Ok(())
}

#[derive(Default)]
struct Hints {
    local: Option<SocketAddr>,
    external: Vec<SocketAddr>,
}

async fn sample(
    c: &Connection,
    stage: &str,
    hints: &mut Hints,
    seq: u8,
    phase: &mut &'static str,
) -> Result<()> {
    let (mut send, mut recv) = c.open_bi().await?;
    *phase = "write";
    send.write_all(&[seq]).await?;
    *phase = "finish";
    send.finish()?;
    *phase = "read";
    let data = recv.read_to_end(96).await?;
    *phase = "validate";
    let (ack, v4, v6): (u8, Option<SocketAddr>, Option<SocketAddr>) = postcard::from_bytes(&data)?;
    ensure!(ack == seq);
    if matches!(stage, "home" | "mobile") {
        hints.external = [v4, v6].into_iter().flatten().filter(external).collect();
    }
    if stage == "home" {
        hints.local = c.paths().iter().find_map(|p| match p.remote_addr() {
            TransportAddr::Ip(a) if p.is_selected() => Some(*a),
            _ => None,
        });
    }
    Ok(())
}

async fn check(
    key: SecretKey,
    other: EndpointId,
    stage: &str,
    hints: &mut Hints,
    forced: Option<&RelayMode>,
) -> Result<bool> {
    let known = stage.starts_with("known_");
    let builder = transport::builder(key, CHECK);
    let (ep, addr) = if let Some(mode) = forced {
        ensure!(!known);
        let urls = mode.relay_map().urls::<Vec<_>>();
        let ep = builder
            .clear_ip_transports()
            .relay_mode(mode.clone())
            .bind()
            .await?;
        (
            ep,
            EndpointAddr::from_parts(other, urls.into_iter().map(TransportAddr::Relay)),
        )
    } else if known {
        let targets = if stage == "known_home" {
            hints.local.into_iter().collect::<Vec<_>>()
        } else {
            hints.external.clone()
        };
        if targets.is_empty() {
            emit(json!({"stage":stage,"event":"no_hint"}))?;
            return Ok(false);
        }
        let ep = builder.clear_relay_transports().bind().await?;
        (
            ep,
            EndpointAddr::from_parts(other, targets.into_iter().map(TransportAddr::Ip)),
        )
    } else {
        let net = Network::internet();
        let ep = transport::internet(builder)
            .relay_mode(net.relay_mode())
            .bind()
            .await?;
        (ep, transport::via_relays(other, net))
    };
    let start = Instant::now();
    if !known {
        if stage != "back" && forced.is_none() {
            gateway(stage).await?;
        }
        let _ = timeout(WAIT, ep.online()).await;
    }
    snapshot(&ep, stage, start, None, "dial")?;
    let result = measure(&ep, addr, stage, hints, start, forced.is_some()).await;
    ep.close().await;
    result
}

async fn measure(
    ep: &Endpoint,
    addr: EndpointAddr,
    stage: &str,
    hints: &mut Hints,
    start: Instant,
    forced: bool,
) -> Result<bool> {
    let other = addr.id;
    let known = stage.starts_with("known_");
    let c = match timeout(WAIT, ep.connect(addr, CHECK)).await {
        Ok(Ok(c)) => c,
        err => {
            let reason = if err.is_err() {
                "timeout"
            } else {
                "dial_error"
            };
            snapshot(ep, stage, start, None, reason)?;
            return Ok(false);
        }
    };
    ensure!(c.remote_id() == other && c.alpn() == CHECK);
    if known {
        ensure!(transport::selected(&c) == "direct");
    }
    snapshot(ep, stage, start, Some(&c), "connected")?;
    let delays: &[u64] = match stage {
        "home" if forced => &[0, 3, 12, 30, 50],
        // Optional laboratory run past both QAD expiry and the upgrade interval.
        "home" if std::env::var("KILOGRAM_LINK_HOLD").as_deref() == Ok("1") => &[0, 6, 16, 38, 68],
        "mobile" if !forced => &[0, 5, 16, 38, 68],
        "mobile" => &[0, 3, 12, 30, 50],
        "home" | "back" => &[0, 2, 6],
        _ => &[0],
    };
    let connected = tokio::time::Instant::now();
    let mut complete = true;
    for (seq, n) in (1u8..).zip(delays) {
        sleep_until(connected + Duration::from_secs(*n)).await;
        let mut phase = "open";
        snapshot(ep, stage, start, Some(&c), "attempt")?;
        let tick = Instant::now();
        let result = 'timed: {
            let operation = timeout(WAIT, sample(&c, stage, hints, seq, &mut phase));
            tokio::pin!(operation);
            for delay in [1, 3] {
                tokio::select! {
                    result = &mut operation => break 'timed result,
                    _ = tokio::time::sleep(Duration::from_secs(delay)) => {
                        snapshot(ep,stage,start,Some(&c),"waiting")?;
                    }
                }
            }
            operation.await
        };
        let event = match result {
            Ok(Ok(())) => "echo",
            Ok(Err(_)) => "echo_error",
            Err(_) => "echo_timeout",
        };
        emit(
            json!({"stage":stage, "event":"trial", "seq":seq, "phase":phase,
            "result":event, "ms":start.elapsed().as_millis(),"elapsed_ms":tick.elapsed().as_millis()}),
        )?;
        snapshot(ep, stage, start, Some(&c), event)?;
        complete &= event == "echo";
        // Keep the mobile observation window, but never turn a failed
        // exchange into a pass. Each sample has its own stream and number.
        if !complete && stage != "mobile" && !forced {
            return Ok(false);
        }
    }
    if known {
        ensure!(ep.metrics().socket.paths_relay.get() == 0 && transport::selected(&c) == "direct");
    }
    if forced {
        ensure!(
            ep.metrics().socket.paths_direct.get() == 0
                && ep.metrics().socket.paths_relay.get() > 0
        );
    }
    if matches!(stage, "home" | "mobile") && !forced {
        let same_v4 = ep
            .net_report()
            .get()
            .and_then(|r| r.global_v4.or(r.stun_v4))
            .filter(|a| ep.addr().ip_addrs().any(|b| *b == SocketAddr::V4(*a)))
            .and_then(|ours| {
                hints.external.iter().find_map(|a| match a {
                    SocketAddr::V4(theirs) => Some(ours.ip() == theirs.ip()),
                    _ => None,
                })
            });
        emit(json!({
            "stage": stage, "known": hints.local.is_some(),
            "external": hints.external.len(), "same_egress4": same_v4
        }))?;
    }
    c.close(0u32.into(), b"done");
    Ok(complete)
}

async fn dial(
    keys: Vec<SecretKey>,
    other: EndpointId,
    mut rx: mpsc::Receiver<String>,
    forced: Option<RelayMode>,
) -> Result<()> {
    let mut hints = Hints::default();
    for (phase, main, extra) in [
        ("home", 0, Some(1)),
        ("mobile", 3, Some(2)),
        ("back", 4, None),
    ] {
        let command = rx.recv().await.context("missing stage")?;
        if command == "stop" {
            return Ok(());
        }
        ensure!(command == phase, "stage out of order");
        if phase == "mobile" {
            // Only try addresses freshly confirmed by this endpoint on this leg.
            hints.external.clear();
            hints.local = None;
        }
        let ok = check(
            keys[main].clone(),
            other,
            phase,
            &mut hints,
            forced.as_ref(),
        )
        .await?;
        let direct = if let Some(index) = extra.filter(|_| forced.is_none()) {
            Some(check(keys[index].clone(), other, STAGES[index], &mut hints, None).await?)
        } else {
            None
        };
        emit(json!({"completed":phase,"ok":ok,"known_ok":direct}))?;
    }
    Ok(())
}
