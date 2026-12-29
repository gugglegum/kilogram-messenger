//! Cross the dialer role without reusing a peer pair. The initial and
//! reciprocal rounds never receive hints from the fresh-socket trial.
//! Only the control streams disable UDP. Direction comparisons use a fixed
//! relay. Adaptive trials share one control connection for the entire series.
use super::*;

const CONTROL: &[u8] = b"kilogram/direction/control/1";
const DATA: &[u8] = b"kilogram/direction/probe/1";
const RELAY: &str = "aps1";
const PHASES: [&str; 3] = ["home", "mobile", "back"];
// (label, PC socket, laptop socket, PC initiates). ABBA, with each socket
// serving once and dialing once. No two legs share both endpoint identities.
const LEGS: [(&str, usize, usize, bool); 4] = [
    ("pc_to_kept", 0, 0, true),
    ("new_to_pc", 0, 1, false),
    ("kept_to_pc", 1, 0, false),
    ("pc_to_new", 1, 1, true),
];

fn adaptive() -> bool {
    std::env::var("KILOGRAM_DIRECTION_ADAPTIVE").as_deref() == Ok("1")
}

// On an unstable relay path, isolate the UDP experiment from changes in
// the home relay. Only the built-in region labels are accepted.
fn relays(control: bool) -> Result<RelayMode> {
    if control && adaptive() {
        relay_only(&std::env::var("KILOGRAM_DIRECTION_RELAY").unwrap_or_else(|_| "auto".into()))
    } else {
        relay_only(RELAY)
    }
}

async fn bind(key: &SecretKey, control: bool) -> Result<Endpoint> {
    let builder = if control {
        transport::builder(key.clone(), CONTROL).clear_ip_transports()
    } else {
        transport::internet(transport::builder(key.clone(), DATA))
    };
    let ep = builder.relay_mode(relays(control)?).bind().await?;
    timeout(WAIT, ep.online()).await?;
    Ok(ep)
}

async fn connect(ep: &Endpoint, id: EndpointId, alpn: &[u8], dial: bool) -> Result<Connection> {
    let c = if dial {
        let urls = relays(alpn == CONTROL)?.relay_map().urls::<Vec<_>>();
        let addr = EndpointAddr::from_parts(id, urls.into_iter().map(TransportAddr::Relay));
        ep.connect(addr, alpn).await?
    } else {
        // A previous attempt can leave an incomplete handshake in the
        // accept queue. Keep the original deadline and require the exact
        // peer and ALPN before any application bytes can be exchanged.
        let mut skipped = 0;
        loop {
            let incoming = ep.accept().await.context("listener closed")?;
            match incoming.await {
                Ok(c) if c.remote_id() == id && c.alpn() == alpn => break c,
                Ok(c) => {
                    c.close(0u32.into(), b"unexpected");
                    emit(json!({"event":"unexpected_peer"}))?;
                }
                Err(_) => emit(json!({"event":"incomplete_handshake"}))?,
            }
            skipped += 1;
            ensure!(skipped < 4, "too many invalid handshakes");
        }
    };
    ensure!(c.remote_id() == id && c.alpn() == alpn, "unexpected peer");
    Ok(c)
}

async fn echo(c: &Connection, dial: bool, tag: u8) -> Result<()> {
    if dial {
        let (mut send, mut recv) = c.open_bi().await?;
        send.write_all(&[tag]).await?;
        send.finish()?;
        ensure!(recv.read_to_end(1).await? == [tag]);
    } else {
        let (mut send, mut recv) = c.accept_bi().await?;
        ensure!(recv.read_to_end(1).await? == [tag]);
        send.write_all(&[tag]).await?;
        send.finish()?;
    }
    Ok(())
}

// The control connection is always relayed. Neither the Wi-Fi network
// nor the parent changes between controls. Each trial has new UDP ports.
async fn controls(ep: &Endpoint, c: &Connection, dial: bool) -> Result<()> {
    use fresh::Mode::*;
    if adaptive() {
        // A single authenticated relay and fresh sockets throughout. The
        // synthetic preferences are controls, not evidence of prior success.
        let mut learned = None;
        for stage in [
            "parallel",
            "cold",
            "repeat",
            "seed_server",
            "after_server",
            "seed_client",
            "reset_client",
        ] {
            let mode = match stage {
                "parallel" => Race,
                "seed_server" => Adaptive(Some(fresh::Preference::new(c, !dial))),
                "seed_client" => Adaptive(Some(fresh::Preference::new(c, dial))),
                "reset_client" if dial => Adaptive(None),
                _ => Adaptive(learned),
            };
            learned = Box::pin(check_new(ep, c, stage, Instant::now(), dial, mode)).await?;
        }
        return Ok(());
    }
    for (stage, mode) in [
        ("pc_first_1", ServerFirst),
        ("laptop_first_1", ClientFirst),
        ("laptop_first_2", ClientFirst),
        ("pc_first_2", ServerFirst),
        ("laptop_first_3", ClientFirst),
        ("pc_first_3", ServerFirst),
        ("pc_first_4", ServerFirst),
        ("laptop_first_4", ClientFirst),
        ("pc_only_1", ServerOnly),
        ("laptop_only_1", ClientOnly),
        ("both_1", ObserveBoth),
        ("control_udp", Race),
    ] {
        Box::pin(check_new(ep, c, stage, Instant::now(), dial, mode)).await?;
    }
    Ok(())
}

async fn check_new(
    ep: &Endpoint,
    c: &Connection,
    stage: &str,
    start: Instant,
    dial: bool,
    mode: fresh::Mode,
) -> Result<Option<fresh::Preference>> {
    let trace = |event: &'static str| {
        emit(json!({"stage":stage,"event":event,"ms":start.elapsed().as_millis()}))
    };
    let mut marks = Vec::new();
    // A process exit before the buffered summary used to erase the last
    // known phase. Record only coarse milestones, with no endpoint data.
    let mut progress = Ok(());
    let trial = timeout(
        if matches!(mode, fresh::Mode::Adaptive(_)) {
            WAIT * 3
        } else if mode == fresh::Mode::ObserveBoth {
            WAIT * 2
        } else {
            WAIT
        },
        fresh::run(ep, c, Network::internet(), mode, |kind| {
            marks.push((start.elapsed().as_millis(), kind));
            if progress.is_ok() && matches!(kind, "fresh_bound" | "fresh_dial" | "fresh_first_tx" | "fresh_initial" | "fresh_confirmed") {
                progress = emit(json!({"stage":stage,"event":"fresh_progress","phase":kind,"ms":start.elapsed().as_millis()}));
            }
        }),
    )
    .await;
    if !marks.is_empty() {
        emit(json!({"stage":stage,"event":"fresh_marks","marks":marks}))?;
    }
    progress?;
    let path = match trial {
        Ok(path) => path,
        Err(_) => {
            trace("fresh_control_deadline")?;
            None
        }
    };
    let mut learned = None;
    if let Some(path) = &path {
        let exercise = async {
            echo(&path.link, dial, 3).await?;
            echo(&path.link, !dial, 4).await
        };
        if matches!(timeout(WAIT, exercise).await, Ok(Ok(()))) {
            snapshot(&path.socket, stage, start, Some(&path.link), "fresh_echo")?;
            learned = path.order;
        } else {
            trace("fresh_echo_failed")?;
        }
    }
    // Both sides finish the two direct streams before releasing the socket.
    timeout(WAIT * 3, echo(c, dial, 5)).await??;
    drop(path);
    timeout(WAIT, echo(c, dial, 6)).await??;
    trace("fresh_parent_ok")?;
    Ok(learned)
}

struct Socket {
    ep: Endpoint,
    bound: Vec<SocketAddr>,
    initial: Vec<SocketAddr>,
}

fn public(ep: &Endpoint) -> Vec<SocketAddr> {
    ep.addr().ip_addrs().copied().filter(external).collect()
}

impl Socket {
    fn new(ep: Endpoint) -> Self {
        Self {
            bound: ep.bound_sockets(),
            initial: public(&ep),
            ep,
        }
    }

    fn sample(&self, stage: &str, dial: bool) -> Result<()> {
        let now = public(&self.ep);
        let bound = self.ep.bound_sockets();
        emit(json!({"stage":stage,"event":"binding","dial":dial,
            "same_binding4":bound.iter().any(|a|a.is_ipv4() && self.bound.contains(a)),
            "initial4":self.initial.iter().filter(|a|a.is_ipv4()).count(),
            "unchanged4":now.iter().any(|a|a.is_ipv4() && self.initial.contains(a)),
            "external4":now.iter().filter(|a|a.is_ipv4()).count(),
            "external6":now.iter().filter(|a|a.is_ipv6()).count()}))
    }

    async fn probe(&self, stage: &str, peer: EndpointId, dial: bool) -> Result<()> {
        self.sample(stage, dial)?;
        let start = Instant::now();
        snapshot(&self.ep, stage, start, None, "before")?;
        let c = match connect(&self.ep, peer, DATA, dial).await {
            Ok(c) => c,
            Err(error) => {
                emit(json!({"stage":stage,"event":"handshake_error"}))?;
                return Err(error);
            }
        };
        snapshot(&self.ep, stage, start, Some(&c), "accept")?;
        let connected = Instant::now();
        echo(&c, dial, 1).await?;
        snapshot(&self.ep, stage, start, Some(&c), "first")?;
        // The first echo authenticates this particular pair. The auxiliary
        // is allowed only on the same pair and ALPN, without a data stream.
        let observe = async {
            for secs in [1, 3, 7, 11] {
                sleep_until((connected + Duration::from_secs(secs)).into()).await;
                snapshot(&self.ep, stage, start, Some(&c), "sample")?;
            }
            echo(&c, dial, 2).await
        };
        let assist = async {
            if dial {
                let aux = connect(&self.ep, peer, DATA, false).await?;
                snapshot(&self.ep, stage, start, Some(&aux), "aux_accept")?;
                let _ = aux.closed().await;
                let stats = aux.stats();
                emit(
                    json!({"stage":stage,"event":"aux_closed","ms":start.elapsed().as_millis(),
                    "reach":stats.frame_rx.reach_out,"streams":stats.frame_rx.stream+stats.frame_tx.stream}),
                )?;
            } else {
                let mut log = Ok(());
                reciprocal::probe(&self.ep, c.weak_handle(), Network::internet(), false, None, |kind| {
                    if log.is_ok() {
                        log = emit(
                            json!({"stage":stage,"event":kind,"ms":start.elapsed().as_millis()}),
                        );
                    }
                })
                .await;
                log?;
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::pin!(observe);
        tokio::select! {
            result=&mut observe => result?,
            done=assist => {
                done?;
                observe.await?;
            },
        }
        snapshot(&self.ep, stage, start, Some(&c), "echo")?;
        check_new(&self.ep, &c, stage, start, dial, fresh::Mode::Race).await?;
        // Let the client prove receipt before the server drops its handle.
        if dial {
            c.close(0u32.into(), b"done");
        } else {
            let _ = timeout(Duration::from_secs(2), c.closed()).await;
        }
        Ok(())
    }
}

async fn series(
    ctrl: &Connection,
    pc: bool,
    sockets: [&Socket; 2],
    peers: &[EndpointId],
) -> Result<bool> {
    let mut ok = true;
    for (i, (stage, a, b, pc_dials)) in LEGS.into_iter().enumerate() {
        // A start and completion barrier on a separate authenticated connection
        // keep the next leg from overlapping, even if a probe fails.
        echo(ctrl, !pc, 10 + i as u8).await?;
        let (socket, peer) = if pc {
            (sockets[a], peers[b])
        } else {
            (sockets[b], peers[a])
        };
        let probe = Box::pin(socket.probe(stage, peer, pc == pc_dials));
        let result = match timeout(Duration::from_secs(36), probe).await {
            Ok(Ok(())) => "complete",
            Ok(Err(_)) => "probe_error",
            Err(_) => "timeout",
        };
        emit(json!({"stage":stage,"event":result}))?;
        ok &= result == "complete";
        echo(ctrl, !pc, 20 + i as u8).await?;
    }
    Ok(ok)
}

pub(super) async fn run(
    pc: bool,
    keys: Vec<SecretKey>,
    peers: Vec<EndpointId>,
    rx: mpsc::Receiver<String>,
) -> Result<()> {
    // Run the two roles in separate poll frames. In unoptimized Windows
    // builds the combined frame alone occupied over 300 KiB, even while
    // polling a child that didn't use most of those temporaries.
    let order_only =
        adaptive() || std::env::var("KILOGRAM_DIRECTION_ORDER_ONLY").as_deref() == Ok("1");
    if pc {
        Box::pin(receive(keys, peers, rx, order_only)).await
    } else {
        Box::pin(initiate(keys, peers, rx, order_only)).await
    }
}

async fn receive(
    keys: Vec<SecretKey>,
    peers: Vec<EndpointId>,
    mut rx: mpsc::Receiver<String>,
    order_only: bool,
) -> Result<()> {
    let (control, sockets) = if order_only {
        (Box::pin(bind(&keys[0], true)).await?, None)
    } else {
        let (control, first, second) = tokio::try_join!(
            Box::pin(bind(&keys[0], true)),
            Box::pin(bind(&keys[1], false)),
            Box::pin(bind(&keys[2], false))
        )?;
        (control, Some([Socket::new(first), Socket::new(second)]))
    };
    emit(json!({"event":"ready"}))?;
    for (i, stage) in PHASES.into_iter().enumerate() {
        tokio::select! {
            _=rx.recv()=>break,
            session=Box::pin(connect(&control,peers[i],CONTROL,false))=>{
                let c = session?;
                emit(json!({"stage":stage,"event":"accept"}))?;
                let accepted = Instant::now();
                timeout(WAIT,echo(&c,false,1)).await??;
                if adaptive() {
                    snapshot(&control, stage, accepted, Some(&c), "control")?;
                }
                if stage=="mobile" {
                    if let Some(sockets) = &sockets {
                        timeout(Duration::from_secs(165),Box::pin(series(&c,true,[&sockets[0],&sockets[1]],&peers[3..]))).await??;
                    }
                    controls(&control,&c,false).await?;
                }
                timeout(WAIT,echo(&c,false,2)).await??;
                emit(json!({"stage":stage,"event":"reply","ms":accepted.elapsed().as_millis()}))?;
                // finish() only queued the final reply. Keep the connection
                // alive for the receiver's full read window, including QUIC
                // retransmission. The peer closes as soon as it reads it.
                let _ = timeout(WAIT,c.closed()).await;
                if stage == "back" {
                    let _ = rx.recv().await;
                }
            }
        }
    }
    if let Some(sockets) = sockets {
        tokio::join!(sockets[0].ep.close(), sockets[1].ep.close());
    }
    control.close().await;
    emit(json!({"event":"end"}))
}

async fn initiate(
    keys: Vec<SecretKey>,
    peers: Vec<EndpointId>,
    mut rx: mpsc::Receiver<String>,
    order_only: bool,
) -> Result<()> {
    ensure!(rx.recv().await.as_deref() == Some("home"));
    let (home, kept) = if order_only {
        (Box::pin(bind(&keys[0], true)).await?, None)
    } else {
        let (home, kept) = tokio::try_join!(
            Box::pin(bind(&keys[0], true)),
            Box::pin(bind(&keys[3], false))
        )?;
        tokio::time::sleep(Duration::from_secs(3)).await;
        (home, Some(Socket::new(kept)))
    };
    let mut home = Some(home);
    for (i, stage) in PHASES.into_iter().enumerate() {
        if i != 0 {
            let cmd = rx.recv().await;
            if cmd.as_deref() == Some("stop") {
                break;
            }
            ensure!(cmd.as_deref() == Some(stage));
        }
        let control = match home.take() {
            Some(ep) => ep,
            None => Box::pin(bind(&keys[i], true)).await?,
        };
        let c = timeout(WAIT, Box::pin(connect(&control, peers[0], CONTROL, true))).await??;
        timeout(WAIT, echo(&c, true, 1)).await??;
        if let Some(kept) = &kept {
            snapshot(&kept.ep, stage, Instant::now(), None, "retained")?;
        } else {
            snapshot(&control, stage, Instant::now(), Some(&c), "control")?;
        }
        let mut ok = true;
        if stage == "mobile" && kept.is_none() {
            controls(&control, &c, true).await?;
        } else if stage == "mobile"
            && let Some(kept) = &kept
        {
            let fresh = Socket::new(Box::pin(bind(&keys[4], false)).await?);
            tokio::time::sleep(Duration::from_secs(3)).await;
            ok = timeout(
                Duration::from_secs(155),
                Box::pin(series(&c, false, [kept, &fresh], &peers[1..])),
            )
            .await??;
            controls(&control, &c, true).await?;
            tokio::try_join!(
                Box::pin(stun::compare_pair(&kept.ep, "kept")),
                Box::pin(stun::compare_pair(&fresh.ep, "fresh"))
            )?;
            fresh.ep.close().await;
        }
        timeout(WAIT, echo(&c, true, 2)).await??;
        c.close(0u32.into(), b"done");
        control.close().await;
        emit(json!({"completed":stage,"ok":ok}))?;
    }
    if let Some(kept) = kept {
        kept.ep.close().await;
    }
    Ok(())
}
