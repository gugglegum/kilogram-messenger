//! Both private QUIC sockets are deliberately missing from QNT. Only these
//! loopback aliases are visible. No packet chooses a forwarding destination.
use super::*;
use futures_core::Stream;
use iroh::TransportAddr;
use std::pin::Pin;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Default)]
struct Counts {
    tried: [u32; 2],
    passed: [u32; 2],
    learned: [bool; 2],
    reversed: bool,
}

/// The advertised mapping is socket zero. Dependent gateways originate
/// traffic to this peer on socket one, unknown to the other side.
async fn forward(
    gw: &[Gateway; 2],
    local: [SocketAddr; 2],
    activity: watch::Sender<Counts>,
    reverse: Option<watch::Receiver<Option<iroh::endpoint::WeakConnectionHandle>>>,
) -> Result<()> {
    let mut buf = std::array::from_fn::<_, 4, _>(|_| vec![0u8; 65536]);
    let mut contacted = [[[false; 2]; 2]; 2];
    let mut stats = Counts::default();
    loop {
        let [a, b, c, d] = &mut buf;
        let (to, port, (len, src)) = tokio::select! {
            p=gw[0].public[0].recv_from(a)=>(0,0,p?),
            p=gw[0].public[1].recv_from(b)=>(0,1,p?),
            p=gw[1].public[0].recv_from(c)=>(1,0,p?),
            p=gw[1].public[1].recv_from(d)=>(1,1,p?),
        };
        let from = 1 - to;
        ensure!(
            src == local[from] && len > 0,
            "source outside loopback pair"
        );
        let out = usize::from(gw[from].policy == Policy::Dependent);
        stats.tried[from] += 1;
        // A direction-sensitive fixture. Drop all initial traffic, including
        // late retries, until the opposite QNT client actually sent REACH_OUT
        // over a separate authenticated connection and sent UDP from B.
        if let Some(aux) = &reverse
            && !stats.reversed
        {
            stats.reversed = from == 1
                && aux
                    .borrow()
                    .as_ref()
                    .and_then(|w| w.upgrade())
                    .is_some_and(|c| c.stats().frame_rx.reach_out > 0);
            if !stats.reversed {
                activity.send_replace(stats);
                continue;
            }
        }
        contacted[from][out][port] = true;
        let pass = gw[from].policy != Policy::Blocked
            && match gw[to].policy {
                Policy::Open => port == 0,
                Policy::Dependent | Policy::Restricted => contacted[to][port][out],
                Policy::Blocked => false,
            };
        if pass {
            gw[from].public[out]
                .send_to(&buf[to * 2 + port][..len], local[to])
                .await?;
            stats.passed[from] += 1;
            stats.learned[from] |= port == 1;
        }
        activity.send_replace(stats);
    }
}

async fn behind(net: Network, alias: SocketAddr, seed: u8) -> Result<Endpoint> {
    let mut report = iroh::endpoint::NetReportConfig::minimal();
    // The local HTTP probe selects the local relay even without any
    // public QAD service. No captive portal check or Internet endpoints.
    report.https_probes = true;
    report.loopback_nat_lab = true;
    let ep = transport::builder(iroh::SecretKey::from_bytes(&[seed; 32]), transport::ALPN)
        .clear_ip_transports()
        .bind_addr((Ipv4Addr::LOCALHOST, 0))?
        .relay_mode(net.relay_mode())
        .net_report_config(report)
        .external_addr(alias)
        .bind()
        .await?;
    timeout(Duration::from_secs(5), ep.online())
        .await
        .context("loopback relay readiness")?;
    ensure!(
        ep.addr().ip_addrs().copied().collect::<Vec<_>>() == [alias],
        "private socket leaked"
    );
    Ok(ep)
}

async fn direct(c: &Connection, want: SocketAddr) -> Result<()> {
    let mut events = c.path_events();
    loop {
        if transport::selected(c) == "direct" {
            ensure!(
                c.paths()
                    .iter()
                    .any(|p| p.is_selected() && p.remote_addr() == &TransportAddr::Ip(want)),
                "shortcut around NAT"
            );
            return Ok(());
        }
        std::future::poll_fn(|cx| Pin::new(&mut events).poll_next(cx))
            .await
            .context("connection lost")?;
    }
}

async fn round_trip(from: &Connection, to: &Connection, seq: u8) -> Result<()> {
    tokio::try_join!(
        async {
            let (mut tx, mut rx) = from.open_bi().await?;
            tx.write_all(&[seq]).await?;
            tx.finish()?;
            ensure!(rx.read_to_end(1).await? == [seq + 1]);
            Ok::<_, anyhow::Error>(())
        },
        async {
            let (mut tx, mut rx) = to.accept_bi().await?;
            ensure!(rx.read_to_end(1).await? == [seq]);
            tx.write_all(&[seq + 1]).await?;
            tx.finish()?;
            Ok::<_, anyhow::Error>(())
        }
    )?;
    Ok(())
}

async fn exercise(net: Network, left: Policy, right: Policy, reach: bool, seed: u8) -> Result<()> {
    let gw = [Gateway::new(left).await?, Gateway::new(right).await?];
    let (a, b) = tokio::try_join!(
        behind(net, gw[0].public[0].local_addr()?, seed),
        behind(net, gw[1].public[0].local_addr()?, seed + 1)
    )?;
    let local = [a.bound_sockets()[0], b.bound_sockets()[0]];
    let (tx, mut rx) = watch::channel(Counts::default());
    let stats = rx.clone();
    let run = async {
        let (ca, cb) = tokio::try_join!(
            async {
                Ok::<_, anyhow::Error>(
                    a.connect(transport::via_relays(b.id(), net), transport::ALPN)
                        .await?,
                )
            },
            async { Ok::<_, anyhow::Error>(b.accept().await.context("listener")?.await?) }
        )?;
        ensure!(
            ca.remote_id() == b.id() && cb.remote_id() == a.id() && cb.alpn() == transport::ALPN
        );
        if reach {
            tokio::try_join!(
                direct(
                    &ca,
                    gw[1].public[usize::from(right == Policy::Dependent)].local_addr()?
                ),
                direct(
                    &cb,
                    gw[0].public[usize::from(left == Policy::Dependent)].local_addr()?
                )
            )?;
        } else {
            rx.wait_for(|n| n.tried.iter().all(|v| *v > 0)).await?;
            ensure!(transport::selected(&ca) == "relay" && transport::selected(&cb) == "relay");
        }
        let before = *rx.borrow();
        round_trip(&ca, &cb, 1).await?;
        round_trip(&cb, &ca, 3).await?;
        let after = *rx.borrow();
        if reach {
            ensure!(after.passed[0] > before.passed[0] && after.passed[1] > before.passed[1]);
            ensure!(after.learned == [right == Policy::Dependent, left == Policy::Dependent]);
        } else {
            ensure!(after.passed == [0, 0]);
        }
        Ok::<_, anyhow::Error>(())
    };
    let task = async {
        let outcome = timeout(Duration::from_secs(8), run).await;
        eprintln!("gateway case {seed} direct={reach} {:?}", *stats.borrow());
        tokio::join!(a.close(), b.close());
        outcome.context("gateway round deadline")?
    };
    tokio::select! {
        x=forward(&gw,local,tx,None)=>x,
        x=task=>x,
    }
}

#[test]
#[ignore = "integration"]
fn direct_fresh_elects_one_verified_direction() -> Result<()> {
    // Rust tests normally have a larger thread stack than our Windows
    // executable. Exercise both live QUIC peers together on its 1 MiB budget.
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(direction_round)?
        .join()
        .map_err(|_| anyhow::anyhow!("direction worker panicked"))?
}

fn direction_round() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut cfg = ServerConfig::default();
            cfg.relay = Some(relay_tests::local_relay_config()?);
            let relay = Server::spawn(cfg).await?;
            let mut net = Network::internet();
            net.relay_port = Some(relay.http_addr().context("listener")?.port());
            let (a, b) = tokio::try_join!(
                endpoint(111, Some(net), false),
                endpoint(112, Some(net), false)
            )?;
            let run = async {
                tokio::join!(a.online(), b.online());
                let (ca, cb) = tokio::try_join!(
                    async {
                        Ok::<_, anyhow::Error>(
                            a.connect(transport::via_relays(b.id(), net), transport::ALPN)
                                .await?,
                        )
                    },
                    async { Ok::<_, anyhow::Error>(b.accept().await.context("original")?.await?) }
                )?;
                use fresh::Mode::*;
                // Block one acceptor at a time. Both peers still initiate and
                // the surviving connection must carry streams in both directions.
                for (client, server, winner) in [
                    (ClientOnly, ClientOnly, Some("fresh_client_won")),
                    (ServerOnly, ServerOnly, Some("fresh_server_won")),
                    (ServerFirst, ServerFirst, None),
                    (ClientFirst, ClientFirst, None),
                    (ObserveBoth, ObserveBoth, None),
                    (Race, Race, None),
                ] {
                    let (mut left, mut right) = (Vec::new(), Vec::new());
                    let (pa, pb) = tokio::join!(
                        fresh::run(&a, &ca, net, client, |m| left.push(m)),
                        fresh::run(&b, &cb, net, server, |m| right.push(m))
                    );
                    let (Some(pa), Some(pb)) = (pa, pb) else {
                        anyhow::bail!("no winner: {left:?} {right:?}")
                    };
                    ensure!(pa.link.side() != pb.link.side());
                    let chosen = if pa.link.side() == iroh::endpoint::Side::Client {
                        "fresh_client_won"
                    } else {
                        "fresh_server_won"
                    };
                    ensure!(
                        winner.is_none_or(|w| w == chosen)
                            && left.contains(&chosen)
                            && right.contains(&chosen)
                    );
                    if matches!(client, ClientFirst | ServerFirst) {
                        let (early, late) = if client == ClientFirst {
                            (&left, &right)
                        } else {
                            (&right, &left)
                        };
                        ensure!(
                            early.contains(&"fresh_start_sent")
                                && !early.contains(&"fresh_wait_start")
                        );
                        ensure!(
                            late.contains(&"fresh_wait_start")
                                && !late.contains(&"fresh_start_sent")
                        );
                        let ordered = |events: &[&str], a, b| {
                            matches!((events.iter().position(|&x| x == a), events.iter().position(|&x| x == b)),
                                (Some(i), Some(j)) if i < j)
                        };
                        ensure!(ordered(early, "fresh_first_tx", "fresh_start_sent"));
                        ensure!(ordered(late, "fresh_start_received", "fresh_dial"));
                    } else if client == Race {
                        for log in [&left, &right] {
                            ensure!(!log.contains(&"fresh_start_sent") && !log.contains(&"fresh_wait_start"));
                        }
                    }
                    if client == ObserveBoth {
                        for log in [&left, &right] {
                            ensure!(
                                log.contains(&"fresh_out_proof") && log.contains(&"fresh_in_proof")
                            );
                        }
                    }
                    round_trip(&pa.link, &pb.link, 10).await?;
                    round_trip(&pb.link, &pa.link, 13).await?;
                    drop((pa, pb));
                    round_trip(&ca, &cb, 15).await?;
                }
                Box::pin(adaptive_orders(&a, &b, &ca, &cb, net)).await
            };
            let result = timeout(Duration::from_secs(16), run).await;
            tokio::join!(a.close(), b.close());
            relay.shutdown().await?;
            result.context("direction comparison timed out")?
        })
}

async fn adaptive_orders(
    a: &Endpoint,
    b: &Endpoint,
    ca: &Connection,
    cb: &Connection,
    net: Network,
) -> Result<()> {
    use fresh::Mode::*;
    let client = fresh::Preference::new(ca, false);
    let server = fresh::Preference::new(cb, true);
    let mut remembered = (None, None);
    for i in 0..5 {
        let (ma, mb) = match i {
            // One side misses the winning result. Both must retry in reverse
            // order even when the other already has a verified candidate.
            0 => (LoseResult(1), Adaptive(None)),
            1 => (Adaptive(remembered.0), Adaptive(remembered.1)),
            // Only one peer changed networks.
            2 => (Adaptive(None), Adaptive(remembered.1)),
            // Mismatched preferences must not deadlock.
            3 => (Adaptive(Some(client)), Adaptive(remembered.1)),
            _ => (Adaptive(None), LoseResult(2)),
        };
        let (mut left, mut right) = (Vec::new(), Vec::new());
        let (pa, pb, relay) = tokio::join!(
            fresh::run(a, ca, net, ma, |m| left.push(m)),
            fresh::run(b, cb, net, mb, |m| right.push(m)),
            round_trip(ca, cb, 21)
        );
        relay?;
        round_trip(cb, ca, 22).await?;
        for log in [&left, &right] {
            let retried = i == 0 || i == 4;
            ensure!(log.contains(&"fresh_order_reused") == (i == 1));
            ensure!(log.contains(&"fresh_order_reversed") == retried);
            ensure!(
                log.iter().filter(|&&m| m == "fresh_bound").count() == 1 + usize::from(retried)
            );
            ensure!(
                log.contains(&"fresh_confirmed") == (i != 4),
                "case {i}: {log:?}"
            );
            ensure!(!log.contains(&"fresh_deadline"));
        }
        if i == 4 {
            ensure!(pa.is_none() && pb.is_none());
            break;
        }
        let (Some(pa), Some(pb)) = (pa, pb) else {
            anyhow::bail!("split winner")
        };
        remembered = (pa.order, pb.order);
        ensure!(
            remembered
                == if i < 2 {
                    (Some(client), Some(server))
                } else {
                    (
                        Some(fresh::Preference::new(ca, true)),
                        Some(fresh::Preference::new(cb, false)),
                    )
                }
        );
        round_trip(&pa.link, &pb.link, 23).await?;
        round_trip(&pb.link, &pa.link, 24).await?;
    }
    Ok(())
}

async fn fresh_round(net: Network) -> Result<()> {
    // Neither gateway forwards anything. Only a separate socket can work.
    let ga = Gateway::new(Policy::Blocked).await?;
    let gb = Gateway::new(Policy::Blocked).await?;
    let (a, b) = tokio::try_join!(
        behind(net, ga.public[0].local_addr()?, 141),
        behind(net, gb.public[0].local_addr()?, 142)
    )?;
    let mut tasks = JoinSet::new();
    let run = async {
        let (ca, cb) = tokio::try_join!(
            async {
                Ok::<_, anyhow::Error>(
                    a.connect(transport::via_relays(b.id(), net), transport::ALPN)
                        .await?,
                )
            },
            async { Ok::<_, anyhow::Error>(b.accept().await.context("original")?.await?) }
        )?;
        round_trip(&ca, &cb, 3).await?;
        let scope = [7; 32];
        let (tx, mut requests) = mpsc::channel(4);
        let mut ra = routes::Routes::default();
        let mut rb = routes::Routes::default();
        ra.sent(scope, &ca);
        rb.received(scope, &cb);
        for (r, ep) in [(&mut ra, &a), (&mut rb, &b)] {
            r.arm_reciprocal(ep, net, &mut tasks, scope, &tx);
            r.arm_reciprocal(ep, net, &mut tasks, scope, &tx);
        }
        ensure!(tasks.len() == 2);
        // Hold the reverse handshake open instead of rejecting it. The
        // old serial scheduler waited for its full deadline before even
        // offering the new socket. Both directions must upgrade earlier.
        let held = a.accept().await.context("missing reverse attempt")?;
        round_trip(&ca, &cb, 4).await?;
        let change = |r: &mut routes::Routes, cx: &mut std::task::Context<'_>| {
            r.poll(scope, cx)
                .map_or(std::task::Poll::Pending, std::task::Poll::Ready)
        };
        let ready = timeout(transport::WAIT / 2, async {
            tokio::join!(
                std::future::poll_fn(|cx| change(&mut ra, cx)),
                std::future::poll_fn(|cx| change(&mut rb, cx))
            )
        })
        .await
        .context("fresh socket waited for the reverse timeout")?;
        ensure!(matches!(
            ready,
            (
                Event::Path { kind: "direct", .. },
                Event::Path { kind: "direct", .. }
            )
        ));
        held.refuse();
        let fa = ra.fresh_for(&ca).context("missing client path")?;
        let fb = rb.fresh_for(&cb).context("missing server path")?;
        ensure!(fa.remote_id() == b.id() && fb.remote_id() == a.id());
        ensure!(transport::selected(&ca) == "relay" && transport::selected(&cb) == "relay");
        round_trip(&cb, &ca, 5).await?;
        let listener = cb.clone();
        let reader = tx.clone();
        tasks.spawn(async move {
            let _ = transport::serve(listener, net, reader).await;
        });
        for (i, (ep, parent, direct, other, remote)) in [
            (&a, &ca, &fa, &cb, &fb),
            (&b, &cb, &fb, &ca, &fa),
            (&a, &ca, &fa, &cb, &fb),
        ]
        .into_iter()
        .enumerate()
        {
            let route = Route {
                ip: Ipv4Addr::UNSPECIFIED,
                port: 1,
                device: DeviceIdentity::generate()?.device_id(),
                endpoint: *parent.remote_id().as_bytes(),
            };
            let packet = Packet::Chat {
                scope,
                signature: vec![7],
                action: Action::Read {
                    through: 1,
                    event: [1; 32],
                },
            };
            let expected = postcard::to_allocvec(&packet)?;
            let send = transport::attempt(
                ep.clone(),
                net,
                route,
                Some(parent.clone()),
                packet,
                false,
                transport::Signals {
                    fresh: Some(direct.clone()),
                    ..Default::default()
                },
            );
            let handle = async {
                let mut req = requests.recv().await.context("no direct request")?;
                ensure!(
                    req.link.stable_id() == other.stable_id()
                        && req.fresh == Some(remote.stable_id())
                );
                ensure!(postcard::to_allocvec(&req.packet)? == expected);
                if i == 2 {
                    // Lose the direct reply. The original must carry only
                    // the very same request, without another fresh trial.
                    drop(req);
                    req = requests.recv().await.context("no fallback")?;
                    ensure!(req.fresh.is_none() && req.link.stable_id() == other.stable_id());
                    ensure!(postcard::to_allocvec(&req.packet)? == expected);
                }
                ensure!(
                    req.response
                        .send(Response::Chat {
                            signature: vec![1],
                            reply: Reply::Ready
                        })
                        .is_ok()
                );
                Ok::<_, anyhow::Error>(())
            };
            let (answer, ()) = tokio::try_join!(send, handle)?;
            ensure!(
                matches!(answer,transport::Completion::Reply((c,Response::Chat{reply:Reply::Ready,..})) if c.stable_id()==parent.stable_id())
            );
        }
        for (r, ep) in [(&mut ra, &a), (&mut rb, &b)] {
            ensure!(matches!(
                std::future::poll_fn(|cx| change(r, cx)).await,
                Event::Path { kind: "relay", .. }
            ));
            let count = tasks.len();
            r.arm_reciprocal(ep, net, &mut tasks, scope, &tx);
            ensure!(tasks.len() == count);
        }
        ensure!(fa.close_reason().is_some() && fb.close_reason().is_some());
        ensure!(ca.close_reason().is_none() && cb.close_reason().is_none());
        Ok::<_, anyhow::Error>(())
    };
    let result = timeout(Duration::from_secs(14), run).await;
    tasks.shutdown().await;
    tokio::join!(a.close(), b.close());
    result.context("fresh UDP round deadline")?
}

#[test]
#[ignore = "integration"]
fn direct_fresh_socket_and_parent_fallback() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut cfg = ServerConfig::default();
            cfg.relay = Some(relay_tests::local_relay_config()?);
            let relay = Server::spawn(cfg).await?;
            let mut net = Network::internet();
            net.relay_port = Some(relay.http_addr().context("listener")?.port());
            let result = fresh_round(net).await;
            relay.shutdown().await?;
            result
        })
}

async fn reverse_round(net: Network) -> Result<()> {
    let gw = [
        Gateway::new(Policy::Restricted).await?,
        Gateway::new(Policy::Restricted).await?,
    ];
    let public = [gw[0].public[0].local_addr()?, gw[1].public[0].local_addr()?];
    let (a, b) = tokio::try_join!(behind(net, public[0], 131), behind(net, public[1], 132))?;
    let local = [a.bound_sockets()[0], b.bound_sockets()[0]];
    let (tx, mut rx) = watch::channel(Counts::default());
    let (arm, gate) = watch::channel(None);
    let mut tasks = JoinSet::new();
    let run = async {
        let (ca, cb) = tokio::try_join!(
            async {
                Ok::<_, anyhow::Error>(
                    a.connect(transport::via_relays(b.id(), net), transport::ALPN)
                        .await?,
                )
            },
            async { Ok::<_, anyhow::Error>(b.accept().await.context("original")?.await?) }
        )?;
        ensure!(ca.remote_id() == b.id() && cb.remote_id() == a.id());
        rx.wait_for(|n| n.tried.iter().all(|v| *v > 0)).await?;
        ensure!(rx.borrow().passed == [0, 0]);
        let mut routes = routes::Routes::default();
        routes.received([3; 32], &cb);
        let (requests, _) = mpsc::channel(1);
        routes.arm_reciprocal(&b, net, &mut tasks, [3; 32], &requests);
        ensure!(tasks.len() == 1);
        routes.invalidate([3; 32], false, true);
        tasks.join_next().await.context("cancelled probe")??;
        routes.received([3; 32], &cb);
        routes.arm_reciprocal(&b, net, &mut tasks, [3; 32], &requests);
        routes.arm_reciprocal(&b, net, &mut tasks, [3; 32], &requests);
        ensure!(tasks.len() == 1);
        round_trip(&ca, &cb, 10).await?;
        let aux = a
            .accept()
            .await
            .context("missing reverse handshake")?
            .await?;
        ensure!(aux.remote_id() == b.id() && aux.alpn() == transport::ALPN);
        ensure!(transport::selected(&cb) == "relay" && transport::selected(&ca) == "relay");
        round_trip(&cb, &ca, 12).await?;
        arm.send_replace(Some(aux.weak_handle()));
        tokio::try_join!(direct(&ca, public[1]), direct(&cb, public[0]))?;
        ensure!(rx.borrow().reversed);
        tasks.join_next().await.context("probe")??;
        let _ = aux.closed().await;
        // No app streams on the auxiliary. The same two original handles
        // must continue to carry traffic after the auxiliary has gone away.
        ensure!(aux.stats().frame_rx.stream == 0 && aux.stats().frame_tx.stream == 0);
        let before = rx.borrow().passed;
        round_trip(&ca, &cb, 14).await?;
        round_trip(&cb, &ca, 16).await?;
        let after = rx.borrow().passed;
        ensure!(after[0] > before[0] && after[1] > before[1]);
        routes.arm_reciprocal(&b, net, &mut tasks, [3; 32], &requests);
        ensure!(tasks.is_empty());
        Ok::<_, anyhow::Error>(())
    };
    let outcome = tokio::select! {
        f=forward(&gw,local,tx,Some(gate))=>f,
        trial=timeout(Duration::from_secs(8),run)=>trial.context("reverse NAT deadline")?,
    };
    tasks.shutdown().await;
    tokio::join!(a.close(), b.close());
    outcome
}

#[test]
#[ignore = "integration"]
fn direct_reciprocal_upgrades_original_relay() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut cfg = ServerConfig::default();
            cfg.relay = Some(relay_tests::local_relay_config()?);
            let relay = Server::spawn(cfg).await?;
            let mut net = Network::internet();
            net.relay_port = Some(relay.http_addr().context("listener")?.port());
            let result = reverse_round(net).await;
            relay.shutdown().await?;
            result
        })
}

#[test]
#[ignore = "integration"]
fn direct_quic_through_gateways() -> Result<()> {
    use Policy::*;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut cfg = ServerConfig::default();
            cfg.relay = Some(relay_tests::local_relay_config()?);
            let relay = Server::spawn(cfg).await?;
            let mut net = Network::internet();
            net.relay_port = Some(relay.http_addr().context("listener")?.port());
            let outcome = timeout(Duration::from_secs(35), async {
                for (a, b, reach, seed) in [
                    (Restricted, Restricted, true, 121),
                    (Dependent, Open, true, 123),
                    (Open, Dependent, true, 125),
                    (Dependent, Dependent, false, 127),
                    (Blocked, Open, false, 129),
                ] {
                    exercise(net, a, b, reach, seed)
                        .await
                        .with_context(|| format!("case {seed}"))?;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await;
            relay.shutdown().await?;
            outcome?
        })
}
