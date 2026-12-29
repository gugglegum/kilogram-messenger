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
        routes.arm_reciprocal(&b, net, &mut tasks);
        ensure!(tasks.len() == 1);
        routes.invalidate([3; 32], false, true);
        tasks.join_next().await.context("cancelled probe")??;
        routes.received([3; 32], &cb);
        routes.arm_reciprocal(&b, net, &mut tasks);
        routes.arm_reciprocal(&b, net, &mut tasks);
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
        routes.arm_reciprocal(&b, net, &mut tasks);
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
