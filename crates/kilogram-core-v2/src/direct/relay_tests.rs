//! No public DNS lookup or external relay in these tests.
use super::*;
use iroh_relay::server::{RelayConfig, Server, ServerConfig};
use tokio::time::timeout;

// Relay protocol v3 signs the URL. Reserve the port before declaring it,
// then give the very same listener to the server (no bind/unbind race).
pub(super) fn local_relay_config() -> Result<RelayConfig> {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let url = format!("http://{}/", listener.local_addr()?).parse()?;
    let mut relay = RelayConfig::from_http_listener(listener)?;
    relay.relay_urls = Some(iroh_relay::server::RelayUrls::new([url])?);
    Ok(relay)
}

#[test]
#[ignore = "integration"]
fn direct_known_ip_skips_rounds() -> Result<()> {
    known_ip(Ipv4Addr::LOCALHOST.into())
}

#[test]
#[ignore = "integration"]
fn direct_ipv6_loopback_no_relay() -> Result<()> {
    known_ip(std::net::Ipv6Addr::LOCALHOST.into())
}

fn known_ip(ip: std::net::IpAddr) -> Result<()> {
    const TEST: &[u8] = b"kilogram/test/known-ip";
    async fn local(seed: u8, ip: std::net::IpAddr) -> Result<Endpoint> {
        let builder = transport::builder(iroh::SecretKey::from_bytes(&[seed; 32]), TEST);
        let builder = if ip.is_ipv4() {
            transport::with_renewal(builder)
        } else {
            builder
        };
        Ok(builder
            .clear_relay_transports()
            .clear_ip_transports()
            .bind_addr((ip, 0))?
            .bind()
            .await?)
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let a = local(101, ip).await?;
            let b = local(102, ip).await?;
            let addr = b.bound_sockets()[0];
            ensure!(addr.ip() == ip && a.bound_sockets()[0].ip() == ip);
            let target = iroh::EndpointAddr::from_parts(b.id(), [iroh::TransportAddr::Ip(addr)]);
            let result = timeout(Duration::from_secs(5), async {
                let client = async {
                    let c = a.connect(target, TEST).await?;
                    let (mut tx, mut rx) = c.open_bi().await?;
                    tx.write_all(b"a").await?;
                    tx.finish()?;
                    ensure!(rx.read_to_end(1).await? == b"b");
                    Ok::<_, anyhow::Error>(c)
                };
                let server = async {
                    let c = b.accept().await.context("no connection")?.await?;
                    ensure!(c.remote_id() == a.id() && c.alpn() == TEST);
                    let (mut tx, mut rx) = c.accept_bi().await?;
                    ensure!(rx.read_to_end(1).await? == b"a");
                    tx.write_all(b"b").await?;
                    tx.finish()?;
                    Ok::<_, anyhow::Error>(c)
                };
                let (c, s) = tokio::try_join!(client, server)?;
                for (ep, conn) in [(&a, c), (&b, s)] {
                    let m = &ep.metrics().socket;
                    ensure!(transport::selected(&conn) == "direct" && m.paths_direct.get() > 0);
                    ensure!(
                        m.paths_relay.get() == 0
                            && m.holepunch_attempts.get() == 0
                            && m.holepunch_direct_skip.get() > 0
                    );
                }
                Ok::<_, anyhow::Error>(())
            })
            .await;
            tokio::join!(a.close(), b.close());
            result?
        })
}

// Real report timers belong in Scale, never on a per-edit run.
#[test]
#[ignore = "scale"]
fn direct_qad_reuses_live_observation() -> Result<()> {
    local_qad(PortFault::Healthy)
}

#[test]
#[ignore = "scale"]
fn direct_qad_moves_only_after_fresh_observation() -> Result<()> {
    local_qad(PortFault::Outbound)
}

#[test]
#[ignore = "scale"]
fn direct_qad_loses_only_server_replies() -> Result<()> {
    local_qad(PortFault::Inbound)
}

#[test]
#[ignore = "scale"]
fn direct_qad_remaps_external_port() -> Result<()> {
    local_qad(PortFault::Rebind)
}

#[derive(Clone, Copy, PartialEq)]
enum PortFault {
    Healthy,
    Outbound,
    Inbound,
    Rebind,
}

async fn relay_sample(a: &Connection, b: &Connection, value: u8) -> Result<()> {
    ensure!(transport::selected(a) == "relay" && transport::selected(b) == "relay");
    let mut tx = a.open_uni().await?;
    tx.write_all(&[value]).await?;
    tx.finish()?;
    let mut rx = b.accept_uni().await?;
    ensure!(rx.read_to_end(1).await? == [value]);
    Ok(())
}

fn local_qad(fault: PortFault) -> Result<()> {
    let lose_first_port = matches!(fault, PortFault::Inbound | PortFault::Outbound);
    let proxied = fault != PortFault::Healthy;
    use iroh_relay::{RelayQuicConfig, server::QuicConfig, tls::CaTlsConfig};
    use rustls::pki_types::PrivatePkcs8KeyDer;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let ip = Ipv4Addr::LOCALHOST;
            let cert = rcgen::generate_simple_self_signed(vec![ip.to_string()])?;
            let key = PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
            let roots = vec![cert.cert.der().clone()];
            let tls = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(roots.clone(), key.into())?;
            let mut quic = QuicConfig::new((ip, 0));
            quic.server_config = Some(tls);
            let mut config = ServerConfig::default();
            config.relay = Some(local_relay_config()?);
            config.quic = Some(quic);
            let server = Server::spawn(config).await?;
            let udp = server.quic_addr().context("missing QAD listener")?;
            let tcp = server.http_addr().context("missing relay")?;
            ensure!(udp.ip() == ip && tcp.ip() == ip);

            let front = tokio::net::UdpSocket::bind((ip, 0)).await?;
            let observed = front.local_addr()?;
            let rebound = tokio::net::UdpSocket::bind((ip, 0)).await?;
            let changed = rebound.local_addr()?;
            ensure!(changed != observed);
            let target = if proxied { observed } else { udp };
            let relay = iroh::RelayConfig::new(
                format!("http://{tcp}/").parse()?,
                Some(RelayQuicConfig::new(target.port())),
            );
            let mode = iroh::RelayMode::Custom(iroh::RelayMap::from_iter([relay]));
            let peer = if lose_first_port {
                Some(
                    transport::builder(iroh::SecretKey::from_bytes(&[92; 32]), b"qad-local-test")
                        .clear_ip_transports()
                        .relay_mode(mode.clone())
                        .bind()
                        .await?,
                )
            } else {
                None
            };
            let ep = transport::with_renewal(transport::builder(
                iroh::SecretKey::from_bytes(&[91; 32]),
                b"qad-local-test",
            ))
            .clear_ip_transports()
            .bind_addr((ip, 0))?
            .relay_mode(mode)
            .ca_tls_config(CaTlsConfig::custom_roots(roots))
            .bind()
            .await?;
            let original = ep.bound_sockets()[0];
            ensure!(original.ip() == ip);
            let result = timeout(
                Duration::from_secs(if lose_first_port { 90 } else { 40 }),
                async {
                    use iroh::Watcher;
                    let mut reports = ep.net_report();
                    let mut pending = reports.get();
                    let mut first = None;
                    let mut client = original;
                    let mut dropped = false;
                    let mut pair = None;
                    let mut buf = vec![0; 65536];
                    let mut back = vec![0; 65536];
                    let mut new_response = false;
                    loop {
                        // Process each publication once. Forwarded packets can
                        // arrive between an address change and its publication.
                        if let Some(report) = pending.take() {
                            let addr = std::net::SocketAddr::V4(
                                report.global_v4.context("missing QAD mapping")?,
                            );
                            let m = &ep.metrics().net_report;
                            ensure!(m.qad4_empty.get() == 0);
                            if fault == PortFault::Rebind {
                                ensure!(ep.bound_sockets() == [original]);
                                if first.is_none() {
                                    ensure!(addr == observed);
                                } else if addr == changed {
                                    ensure!(new_response && m.qad4_port_changes.get() == 1);
                                    ensure!(m.qad4_refresh_started.get() == 0);
                                    phase("test_remap_observed");
                                    return Ok(());
                                } else {
                                    ensure!(addr == observed && !new_response, "stale port");
                                }
                            } else if !lose_first_port {
                                ensure!(m.qad4_ok.get() == 1 && m.qad4_unresponsive.get() == 0);
                                ensure!(addr == original && m.qad4_started.get() == 1);
                                if first.is_some() {
                                    ensure!(m.qad4_reused.get() >= 1);
                                    return Ok::<_, anyhow::Error>(());
                                }
                            } else {
                                ensure!(m.qad4_ok.get() == 1);
                                ensure!(addr == observed);
                                if first.is_none() {
                                    let peer = peer.as_ref().context("missing relay peer")?;
                                    timeout(Duration::from_secs(5), async {
                                        tokio::join!(ep.online(), peer.online())
                                    }).await.context("local relay v3 registration")?;
                                    let target = iroh::EndpointAddr::from_parts(
                                        peer.id(),
                                        [iroh::TransportAddr::Relay(
                                            format!("http://{tcp}/").parse()?,
                                        )],
                                    );
                                    let (a, b) = tokio::join!(
                                        ep.connect(target, b"qad-local-test"),
                                        async {
                                            Ok::<_, anyhow::Error>(
                                                peer.accept()
                                                    .await
                                                    .context("no relay peer")?
                                                    .await?,
                                            )
                                        }
                                    );
                                    let (a, b) = (a?, b?);
                                    ensure!(a.remote_id() == peer.id() && b.remote_id() == ep.id());
                                    relay_sample(&a, &b, 1).await?;
                                    pair = Some((a, b));
                                }
                                if m.qad4_refresh_ok.get() > 0 {
                                    ensure!(first == Some(addr) && dropped && client != original);
                                    ensure!(
                                        ep.bound_sockets() == [client]
                                            && m.qad4_refresh_started.get() == 1
                                            && m.qad4_refresh_probes.get() == 1
                                            && m.qad4_timeout.get() > 0
                                    );
                                    ensure!(m.qad4_lost.get() == 0 && m.qad4_refresh_ok.get() == 1);
                                    ensure!(m.qad4_unresponsive.get() == 1 && m.qad4_reused.get() == 0);
                                    phase("test_silence_detected_without_stale_report");
                                    // No dial or accept after the socket swap. Reverse direction
                                    // on the same connection proves that its state survived.
                                    let (a, b) = pair.as_ref().context("missing original pair")?;
                                    relay_sample(b, a, 2).await?;
                                    return Ok(());
                                }
                                ensure!(ep.bound_sockets() == [original]);
                            }
                            first = Some(addr);
                        }
                        // Drop just one direction, or change only the source port
                        // observed by a real QUIC server. No OS interface signals.
                        tokio::select! {
                            r=reports.updated()=>{pending=r?;}
                            r=rebound.recv_from(&mut back), if fault==PortFault::Rebind=>{
                                let(n,src)=r?;
                                ensure!(src==udp && first.is_some());
                                new_response=true;
                                front.send_to(&back[..n],original).await?;
                            }
                            r=front.recv_from(&mut buf), if proxied=>{
                                let(n,src)=r?;
                                ensure!(src.ip()==ip);
                                if src==udp {
                                    if first.is_some() && fault==PortFault::Inbound && client==original {
                                        dropped=true;
                                    } else if first.is_none() || fault!=PortFault::Rebind {
                                        front.send_to(&buf[..n],client).await?;
                                    }
                                }else if first.is_some() && src==original && fault==PortFault::Rebind {
                                    rebound.send_to(&buf[..n],udp).await?;
                                }else if first.is_some() && src==original
                                    && (fault==PortFault::Outbound || client!=original) {
                                    dropped=true;
                                }else{
                                    ensure!(src==client || (first.is_some() && client==original));
                                    client=src;
                                    front.send_to(&buf[..n],udp).await?;
                                }
                            }
                        }
                    }
                },
            )
            .await;
            ep.close().await;
            if let Some(peer) = peer {
                peer.close().await;
            }
            server.shutdown().await?;
            result?
        })
}

struct Client {
    tx: mpsc::Sender<Command>,
    rx: mpsc::Receiver<Event>,
    relayed: bool,
    network: mpsc::Sender<Change>,
    retiring: tokio::sync::oneshot::Receiver<()>,
}

impl Client {
    async fn send(&self, command: Command) -> Result<()> {
        self.tx
            .send(command)
            .await
            .map_err(|_| anyhow::anyhow!("owner stopped"))
    }

    async fn next(&mut self, accept: impl Fn(&Event) -> bool) -> Result<Event> {
        loop {
            let evt = self.rx.recv().await.context("owner closed")?;
            match &evt {
                Event::Error { reason } => anyhow::bail!("owner error: {reason}"),
                Event::JoinFailed | Event::Expired => anyhow::bail!("pair failed"),
                Event::Path { kind, .. } => {
                    ensure!(*kind == "relay");
                    self.relayed = true;
                }
                _ => {}
            }
            if accept(&evt) {
                return Ok(evt);
            }
        }
    }

    async fn check(&mut self) -> Result<String> {
        let Event::Compare { code, .. } = self.next(|e| matches!(e, Event::Compare { .. })).await?
        else {
            unreachable!()
        };
        Ok(code)
    }
}

fn client(
    dir: &Path,
    network: Network,
    create: bool,
) -> (Client, impl Future<Output = Result<()>> + '_) {
    // Loopback only. Refuse even a test configuration error before opening sockets.
    assert!(network.relay_port.is_some());
    let (tx, cmds) = mpsc::channel(10);
    let (out, rx) = mpsc::channel(32);
    let (changes, mut monitor) = Monitor::simulated();
    let (notify, retiring) = tokio::sync::oneshot::channel();
    monitor.retiring = Some(notify);
    (
        Client {
            tx,
            rx,
            relayed: false,
            network: changes,
            retiring,
        },
        run_watched(
            dir,
            create,
            network,
            cmds,
            move |evt| {
                out.try_send(evt)
                    .map_err(|_| anyhow::anyhow!("event overflow"))
            },
            Some(monitor),
        ),
    )
}

async fn opened_pair(a: &mut Client, b: &mut Client, known: Option<String>) -> Result<String> {
    for c in [&mut *a, &mut *b] {
        c.next(|e| {
            matches!(
                e,
                Event::Opened {
                    mode: "internet",
                    ..
                }
            )
        })
        .await?;
    }

    let scope = if let Some(scope) = known {
        scope
    } else {
        a.send(Command::Invite).await?;
        let Event::Invitation { ticket, .. } =
            a.next(|e| matches!(e, Event::Invitation { .. })).await?
        else {
            unreachable!()
        };
        b.send(Command::Join { ticket }).await?;
        b.next(|e| matches!(e, Event::Joining { response: None }))
            .await?;
        let code = a.check().await?;
        ensure!(code == b.check().await?);
        a.send(Command::Confirm {
            code: code.clone(),
            name: "B".into(),
        })
        .await?;
        b.send(Command::Confirm {
            code,
            name: "A".into(),
        })
        .await?;
        let Event::Paired { scope, .. } = a.next(|e| matches!(e, Event::Paired { .. })).await?
        else {
            unreachable!()
        };
        b.next(|e| matches!(e,Event::Paired{scope:s,..} if s==&scope))
            .await?;
        scope
    };
    Ok(scope)
}

async fn via_relay(a: &mut Client, b: &mut Client, known: Option<String>) -> Result<String> {
    let long_loss = known.is_none();
    let scope = opened_pair(a, b, known).await?;
    a.send(Command::Select {
        scope: scope.clone(),
    })
    .await?;
    let Event::Selected { view, .. } = a.next(|e| matches!(e, Event::Selected { .. })).await?
    else {
        unreachable!()
    };
    let request = encode(&[7; 16]);
    a.send(Command::Send {
        scope: scope.clone(),
        view,
        request: request.clone(),
        text: "проверка".into(),
    })
    .await?;
    let Event::Sent { event_id, .. } = a
        .next(|e| {
            matches!(
                e,
                Event::Sent {
                    number: 1,
                    delivered: false,
                    ..
                }
            )
        })
        .await?
    else {
        unreachable!()
    };
    b.next(|e|matches!(e,Event::Incoming{item,scope:s} if s==&scope && item.request==request && item.text=="проверка" && item.event_id==event_id)).await?;
    b.send(Command::Flush {
        scope: scope.clone(),
    })
    .await?;
    a.next(|e| matches!(e,Event::Delivered{last:1,scope:s,..} if s==&scope))
        .await?;
    if !a.relayed {
        a.next(|e| matches!(e, Event::Path { .. })).await?;
    }
    a.send(Command::Status {
        scope: scope.clone(),
        request,
    })
    .await?;
    a.next(|e| matches!(e,Event::Sent{event_id:id,delivered:true,..} if id==&event_id))
        .await?;
    if !b.relayed {
        b.next(|e| matches!(e, Event::Path { .. })).await?;
    }
    // With both connections still healthy, a local interface loss must
    // immediately clear the badge and prevent dials, but allow durable Send.
    a.network.send(Change::Down).await?;
    a.next(|e| matches!(e, Event::Unavailable{scope:s} if s == &scope))
        .await?;
    let request = encode(&[8; 16]);
    a.send(Command::Send {
        scope: scope.clone(),
        view,
        request: request.clone(),
        text: "offline".into(),
    })
    .await?;
    let Event::Sent {
        event_id,
        number: 2,
        delivered: false,
        ..
    } = a.rx.recv().await.context("missing offline send")?
    else {
        anyhow::bail!("unexpected activity while offline");
    };
    a.send(Command::Status {
        scope: scope.clone(),
        request: request.clone(),
    })
    .await?;
    ensure!(
        matches!(a.rx.recv().await, Some(Event::Sent{event_id:id, delivered:false,..}) if id==event_id)
    );
    if long_loss {
        // Observe an explicit QUIC close at the peer and race the return
        // with actual retirement. No sleep or second application send.
        b.next(|e| matches!(e,Event::Unavailable{scope:s} if s==&scope))
            .await?;
        a.send(Command::Status {
            scope: scope.clone(),
            request: request.clone(),
        })
        .await?;
        ensure!(
            matches!(a.rx.recv().await, Some(Event::Sent{event_id:id, delivered:false,..}) if id==event_id)
        );
        (&mut a.retiring).await?;
    }
    a.network
        .send(if long_loss { Change::Up } else { Change::Moved })
        .await?;
    // NCSI and gateway info can arrive while a real encrypted push is pending.
    a.network.send(Change::Profile).await?;
    a.network.send(Change::Gateway).await?;
    a.next(|e| matches!(e,Event::Connecting{scope:s} if s==&scope))
        .await?;
    b.next(|e| matches!(e,Event::Incoming{item,scope:s} if s==&scope && item.request==request && item.number==2 && item.event_id==event_id && item.text=="offline")).await?;
    // Completing Push publishes the exact in-memory receipt before the
    // recovered route. Neither event may be replaced by another dial.
    ensure!(
        matches!(
            a.rx.recv().await,
            Some(Event::Buffered { scope: s, number: 2, .. }) if s == scope
        ),
        "expected the second message's receipt on the first attempt"
    );
    ensure!(
        matches!(
            a.rx.recv().await,
            Some(Event::Path { scope: s, kind: "relay" }) if s == scope
        ),
        "second connect, invalidation or unexpected send result"
    );
    b.send(Command::Flush {
        scope: scope.clone(),
    })
    .await?;
    a.next(|e| matches!(e,Event::Delivered{last:2,scope:s,..} if s==&scope))
        .await?;
    a.send(Command::Status {
        scope: scope.clone(),
        request,
    })
    .await?;
    a.next(|e| matches!(e,Event::Sent{event_id:id,delivered:true,..} if id==&event_id))
        .await?;
    // Shutting down the other endpoint must clear the route without
    // publishing another message or probing the contact from Kilogram.
    b.send(Command::Stop).await?;
    a.next(|e| matches!(e,Event::Unavailable{scope:s} if s==&scope))
        .await?;
    a.send(Command::Stop).await?;
    Ok(scope)
}

#[test]
#[ignore = "integration"]
fn direct_relay_attachment_resume() -> Result<()> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        let mut config=ServerConfig::default();
        config.relay=Some(local_relay_config()?);
        let relay=Server::spawn(config).await?;
        let addr=relay.http_addr().context("missing listener")?;
        ensure!(addr.ip()==Ipv4Addr::LOCALHOST);
        let mut network=Network::internet();
        network.relay_port=Some(addr.port());
        let area=tempfile::tempdir()?;
        let (left,right)=(area.path().join("a"),area.path().join("b"));
        let src=area.path().join("данные.bin");
        let target=area.path().join("received.bin");
        let mut file=std::fs::File::create_new(&src)?;
        let mut hash=blake3::Hasher::new();
        for n in 0..257usize {
            let buf=vec![n as u8;65536];
            std::io::Write::write_all(&mut file,&buf)?;
            hash.update(&buf);
        }
        drop(file);
        let result=timeout(Duration::from_secs(90),async{
            let (mut a,oa)=client(&left,network,true);
            let (mut b,ob)=client(&right,network,true);
            let (_,_,scope)=tokio::try_join!(oa,ob,async{
                let scope=opened_pair(&mut a,&mut b,None).await?;
                a.send(Command::Select{scope:scope.clone()}).await?;
                let Event::Selected{view,..}=a.next(|e|matches!(e,Event::Selected{..})).await? else{unreachable!()};
                a.send(Command::SendFile{scope:scope.clone(),view,request:encode(&[10;16]),path:src.to_string_lossy().into()}).await?;
                a.next(|e| matches!(e,Event::Sent{number:1,..})).await?;
                // No select or get_file at the receiver. Stop at a durable window.
                b.next(|e|matches!(e,Event::Transfer{received,..} if *received==4*sqlcipher::PART)).await?;
                b.send(Command::Stop).await?;
                a.send(Command::Stop).await?;
                Ok::<_,anyhow::Error>(scope)
            })?;
            let (mut a,oa)=client(&left,network,false);
            let (mut b,ob)=client(&right,network,false);
            tokio::try_join!(oa,ob,async{
                let scope=opened_pair(&mut a,&mut b,Some(scope)).await?;
                let Event::Transfer{received,..}=b.next(|e|matches!(e,Event::Transfer{..})).await? else{unreachable!()};
                ensure!(received>4*sqlcipher::PART,"download started over");
                b.next(|e|matches!(e,Event::FileCached{..})).await?;
                // Reply without selecting a chat, exactly like the popup.
                b.send(Command::Ui{serial:73,body:Box::new(Command::QuickReply{
                    scope:scope.clone(),request:encode(&[11;16]),text:"из уведомления".into()
                })}).await?;
                b.next(|e|matches!(e,Event::Result{serial:73,response} if matches!(&**response, Event::Sent{number:1,..}))).await?;
                a.next(|e|matches!(e,Event::Incoming{item,..} if item.text=="из уведомления")).await?;
                b.send(Command::Select{scope:scope.clone()}).await?;
                let Event::Selected{view,..}=b.next(|e|matches!(e,Event::Selected{..})).await? else{unreachable!()};
                b.send(Command::GetFile{inspect:true,scope:scope.clone(),view,number:1,outgoing:false,destination:None}).await?;
                let Event::FileHandle{token,len,..}=b.next(|e|matches!(e,Event::FileHandle{..})).await? else{unreachable!()};
                ensure!(len==257*65536);
                let (answer,block)=std::sync::mpsc::channel();
                b.send(Command::MediaBlock{scope:scope.clone(),token,outgoing:false,part:2,answer}).await?;
                let bytes=tokio::task::spawn_blocking(move||block.recv_timeout(Duration::from_secs(5))).await??;
                ensure!(bytes.len()==sqlcipher::PART && bytes[0]==1 && bytes[bytes.len()-1]==2);
                b.send(Command::GetFile{inspect:false,scope,view,number:1,outgoing:false,destination:Some(target.to_string_lossy().into())}).await?;
                b.next(|e|matches!(e,Event::FileSaved{..})).await?;
                let mut actual=blake3::Hasher::new();
                std::io::copy(&mut std::fs::File::open(&target)?,&mut actual)?;
                ensure!(hash.finalize()==actual.finalize() && b.relayed);
                a.send(Command::Stop).await?;
                b.send(Command::Stop).await?;
                Ok::<_,anyhow::Error>(())
            })?;
            Ok::<_,anyhow::Error>(())
        }).await;
        relay.shutdown().await?;
        result.context("attachment resume timed out")?
    })
}

#[test]
#[ignore = "integration"]
fn direct_relay_only_pair_post_reopen_reverse() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut config = ServerConfig::default();
            config.relay = Some(local_relay_config()?);
            let relay = Server::spawn(config).await?;
            let addr = relay.http_addr().context("missing listener")?;
            ensure!(addr.ip() == Ipv4Addr::LOCALHOST);
            let mut network = Network::internet();
            network.relay_port = Some(addr.port());
            let area = tempfile::tempdir()?;
            let (left, right) = (area.path().join("a"), area.path().join("b"));
            let result = timeout(Duration::from_secs(30), async {
                // Initial startup in an outage must not require a live bind.
                let (mut owner, sockets) = device::open(&left, true, network, false).await?;
                let local = owner.local;
                ensure!(sockets.endpoint().is_none());
                owner.shutdown(None, true).await?;
                sockets.close().await?;
                drop(owner);
                let (mut owner, sockets) = device::open(&left, false, network, false).await?;
                ensure!(
                    sockets.endpoint().is_none()
                        && owner.local.endpoint == local.endpoint
                        && owner.local.device == local.device
                );
                owner.shutdown(None, true).await?;
                sockets.close().await?;
                drop(owner);

                let mut scope = None;
                for create in [true, false] {
                    let (mut a, owner_a) = client(&left, network, false);
                    let (mut b, owner_b) = client(&right, network, create);
                    let turn = if create {
                        via_relay(&mut a, &mut b, scope)
                    } else {
                        via_relay(&mut b, &mut a, scope)
                    };
                    let (_, _, id) = tokio::try_join!(owner_a, owner_b, turn)?;
                    scope = Some(id);
                }
                Ok::<_, anyhow::Error>(())
            })
            .await;
            relay.shutdown().await?;
            result.context("isolated relay timed out")?
        })
}

#[test]
#[ignore = "integration"]
fn direct_network_epoch_cancels_wait_and_restores_receipts() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let area = tempfile::tempdir()?;
            let (mut node, ep) =
                device::open(&area.path().join("a"), true, Network::local(), true).await?;
            let scope = [4; 32];
            let contact = Contact {
                scope,
                remote: Route {
                    ip: Ipv4Addr::LOCALHOST,
                    port: node.local.port,
                    device: DeviceIdentity::generate()?.device_id(),
                    endpoint: node.local.endpoint,
                },
                transcript: [5; 32],
            };
            let mut peer = Peer::new(contact, true, node.network, false);
            peer.backoff = 5;
            peer.retry = Some(Instant::now() + Duration::from_secs(16));
            node.peers.insert(scope, peer);
            let mut jobs = JoinSet::new();
            let mut events = Vec::new();
            ensure!(
                node.schedule(ep.endpoint(), &mut jobs, &mut events)?
                    .is_some()
                    && jobs.is_empty()
            );
            node.network_changed(true, &mut events)?;
            node.schedule(ep.endpoint(), &mut jobs, &mut events)?;
            ensure!(jobs.len() == 1 && node.peers[&scope].backoff == 0);
            // Change again before the obsolete job can poll its socket.
            node.network_changed(false, &mut events)?;
            node.schedule(ep.endpoint(), &mut jobs, &mut events)?;
            ensure!(jobs.len() == 1 && node.peers[&scope].hello);
            let stale = jobs.join_next().await.context("no cancelled job")??;
            ensure!(stale.result.is_err());
            node.network_changed(true, &mut events)?;
            let peer = node.peers.get_mut(&scope).context("no peer")?;
            peer.flight = Some(Flight::Saved(1, 3));
            peer.saved = Some((4, 6));
            events.clear();
            node.complete(stale, &mut events)?;
            ensure!(
                events.is_empty() && matches!(node.peers[&scope].flight, Some(Flight::Saved(1, 3)))
            );
            node.network_changed(true, &mut events)?;
            node.refine_network()?;
            ensure!(node.peers[&scope].saved == Some((1, 6)) && node.peers[&scope].probe.is_none());
            let peer = node.peers.get_mut(&scope).context("no peer")?;
            // A failed receipt restores its in-flight prefix ahead of
            // concurrent arrivals. No message debt or periodic idle wake.
            peer.hello = false;
            for delay in [1, 2, 4, 0] {
                let peer = node.peers.get_mut(&scope).context("no peer")?;
                peer.flight = Some(Flight::Saved(1, 3));
                peer.saved = Some((4, 6));
                let now = Instant::now();
                node.complete(
                    Outcome {
                        scope: Some(scope),
                        serial: node.network_epoch,
                        result: Err(anyhow::anyhow!("lost proof")),
                    },
                    &mut events,
                )?;
                let at = node.schedule(ep.endpoint(), &mut jobs, &mut events)?;
                ensure!(jobs.is_empty() && node.peers[&scope].saved == Some((1, 6)));
                if delay == 0 {
                    ensure!(at.is_none());
                } else {
                    ensure!(at.is_some_and(|t| t >= now + Duration::from_secs(delay)
                        && t <= Instant::now() + Duration::from_secs(delay)));
                }
            }
            node.refine_network()?;
            let peer = node.peers.get_mut(&scope).context("no peer")?;
            ensure!(matches!(peer.receipt_retry, delivery::BoundedRetry::Ready));
            peer.saved = None;
            node.selected = Some((scope, 1));
            node.network_changed(true, &mut events)?;
            node.schedule(ep.endpoint(), &mut jobs, &mut events)?;
            let serial = node.network_epoch;
            events.clear();
            node.refine_network()?;
            node.refine_network()?;
            node.schedule(ep.endpoint(), &mut jobs, &mut events)?;
            ensure!(serial == node.network_epoch && events.is_empty() && jobs.len() == 1);
            let peer = node.peers.get_mut(&scope).context("no peer")?;
            ensure!(
                matches!(peer.flight, Some(Flight::Probe(_)))
                    && peer.probe.is_some()
                    && peer.cancel.is_some()
            );
            peer.prioritize_work();
            ensure!(
                matches!(peer.flight, Some(Flight::Probe(_)))
                    && peer.probe.is_none()
                    && peer.expedite.is_none()
                    && peer.cancel.is_some()
            );
            // The priority signal alone does not abort this connection.
            // A real network loss must still cancel the priming job.
            node.network_changed(false, &mut events)?;
            let cancelled = jobs.join_next().await.context("no cancelled probe")??;
            ensure!(cancelled.result.is_err());
            events.clear();
            node.complete(cancelled, &mut events)?;
            let peer = &node.peers[&scope];
            ensure!(
                events.is_empty()
                    && peer.flight.is_none()
                    && peer.probe.is_none()
                    && peer.backoff == 0
                    && peer.retry.is_none()
            );
            node.network_changed(true, &mut events)?;
            node.schedule(ep.endpoint(), &mut jobs, &mut events)?;
            ensure!(jobs.len() == 1);
            events.clear();
            // The profile is still online. A real gateway replacement
            // invalidates old work but must not flash Offline mid-probe.
            ensure!(events.is_empty() && jobs.len() == 1);
            let epoch = node.network_epoch;
            node.network_changed(true, &mut events)?;
            let previous = jobs.join_next().await.context("missing old probe")??;
            ensure!(previous.result.is_err() && epoch != node.network_epoch);
            node.complete(previous, &mut events)?;
            node.schedule(ep.endpoint(), &mut jobs, &mut events)?;
            ensure!(events.is_empty() && jobs.len() == 1);
            node.network_changed(false, &mut events)?;
            ensure!(matches!(events.as_slice(), [Event::Unavailable { .. }]));
            jobs.shutdown().await;
            ep.close().await?;
            Ok(())
        })
}

async fn establish(left: &Path, right: &Path, network: Network) -> Result<String> {
    let scope = {
        let (mut a, owner_a) = client(left, network, true);
        let (mut b, owner_b) = client(right, network, true);
        let enroll = async {
            let scope = opened_pair(&mut a, &mut b, None).await?;
            a.send(Command::Stop).await?;
            b.send(Command::Stop).await?;
            Ok::<_, anyhow::Error>(scope)
        };
        tokio::try_join!(owner_a, owner_b, enroll)?.2
    };
    Ok(scope)
}

// Use two real SQLCipher owners. Control only the remote delivery of the
// handshake and response so each stalled phase has an unambiguous cause.
async fn interrupted(network: Network) -> Result<()> {
    let area = tempfile::tempdir()?;
    let (left, right) = (area.path().join("a"), area.path().join("b"));
    let scope = establish(&left, &right, network).await?;
    let id = parse(&scope)?;
    let (mut a, sa) = device::open(&left, false, network, true).await?;
    let (mut b, sb) = device::open(&right, false, network, true).await?;
    let ea = sa.endpoint().context("missing sender")?;
    let eb = sb.endpoint().context("missing receiver")?;
    tokio::join!(ea.online(), eb.online());
    let mut jobs = JoinSet::new();
    let mut out = vec![];
    let mut incoming = vec![];
    let Event::Selected { view, .. } = a.control(
        Command::Select {
            scope: scope.clone(),
        },
        false,
        Some(ea),
        &mut jobs,
        &mut out,
    )?
    else {
        anyhow::bail!("selection")
    };
    a.schedule(Some(ea), &mut jobs, &mut out)?;
    let warm = eb.accept().await.context("hello")?.await?;
    let (_held, mut read) = warm.accept_bi().await?;
    let hello = decode(&read.read_to_end(MAX_BYTES + 4096).await?)?;
    ensure!(matches!(
        hello,
        Packet::Chat {
            action: Action::Hello,
            ..
        }
    ));
    ensure!(matches!(
        b.handle(&warm, hello, &mut incoming)?,
        Response::Chat {
            reply: Reply::Ready,
            ..
        }
    ));
    phase("test_hello_withheld");

    // Keep the same two identities and outboxes. Separate loopback sockets
    // give us a real direct path while fresh dials can only use the test relay.
    let ((ip_a, _), (ip_b, _)) = tokio::try_join!(
        transport::bind(ea.secret_key().clone(), Network::local(), 0),
        transport::bind(eb.secret_key().clone(), Network::local(), 0)
    )?;
    let mut previous = None;
    const LAST: u64 = 8;
    for number in 1..=LAST {
        if number == 7 {
            let addr = iroh::EndpointAddr::new(ip_b.id()).with_ip_addr(ip_b.bound_sockets()[0]);
            let (client, server) = tokio::try_join!(
                async { Ok::<_, anyhow::Error>(ip_a.connect(addr, warm.alpn()).await?) },
                async {
                    Ok::<_, anyhow::Error>(ip_b.accept().await.context("direct dial")?.await?)
                }
            )?;
            ensure!(transport::selected(&client) == "direct");
            a.peers.get_mut(&id).context("sender")?.link = Some(client);
            previous = Some(server);
        }
        let request = encode(&[number as u8; 16]);
        if (2..=4).contains(&number) {
            a.network_changed(false, &mut out)?;
            a.network_changed(true, &mut out)?;
        }
        let mut stalled = None;
        if number == 4 {
            a.schedule(Some(ea), &mut jobs, &mut out)?;
            ensure!(matches!(a.peers[&id].flight, Some(Flight::Probe(_))));
            stalled = Some(eb.accept().await.context("probe handshake")?);
            phase("test_probe_held_before_send");
        }
        let cmd = Command::Send {
            scope: scope.clone(),
            view,
            request: request.clone(),
            text: format!("test-{number}"),
        };
        let Event::Sent {
            event_id,
            number: n,
            delivered: false,
            ..
        } = a.control(cmd, false, Some(ea), &mut jobs, &mut out)?
        else {
            anyhow::bail!("no durable send")
        };
        ensure!(n == number);
        let mut rescued = None;
        if number == 4 {
            let c = eb
                .accept()
                .await
                .context("waiting for urgent handshake")?
                .await?;
            let (send, mut recv) = c.accept_bi().await?;
            let hello = decode(&recv.read_to_end(MAX_BYTES + 4096).await?)?;
            ensure!(matches!(
                hello,
                Packet::Chat {
                    action: Action::Hello,
                    ..
                }
            ));
            b.handle(&c, hello, &mut incoming)?;
            rescued = Some((c, send));
        }
        if number == 1 || number == 4 {
            let outcome = jobs.join_next().await.context("hello stuck")??;
            ensure!(matches!(
                outcome.result,
                Ok(transport::Completion::Primed(..))
            ));
            a.complete(outcome, &mut out)?;
            if number == 1 {
                ensure!(a.peers[&id].verified.is_none());
                ensure!(
                    !out.iter()
                        .any(|e| matches!(e, Event::Delivered { .. } | Event::Path { .. }))
                );
            }
        }
        if number == 8 {
            ensure!(matches!(
                out.iter().rev().find(|e| matches!(
                    e,
                    Event::Path { .. } | Event::Connecting { .. } | Event::Unavailable { .. }
                )),
                Some(Event::Path { kind: "direct", .. })
            ));
            phase("test_warm_direct");
        }
        a.schedule(Some(ea), &mut jobs, &mut out)?;
        ensure!(jobs.len() == 1);
        let mut unanswered = None;
        if matches!(number, 2 | 5 | 8) {
            let c = if number != 2 {
                ensure!(a.peers[&id].handover.is_none());
                let c = previous.take().context("missing warm connection")?;
                let expected = if number == 8 { "direct" } else { "relay" };
                ensure!(transport::selected(&c) == expected);
                c
            } else {
                eb.accept().await.context("first dial")?.await?
            };
            let (send, mut recv) = c.accept_bi().await?;
            let raw = recv.read_to_end(MAX_BYTES + 4096).await?;
            ensure!(matches!(
                b.handle(&c, decode(&raw)?, &mut incoming)?,
                Response::Chat {
                    reply: Reply::Buffered,
                    ..
                }
            ));
            b.control(
                Command::Flush {
                    scope: scope.clone(),
                },
                false,
                Some(eb),
                &mut JoinSet::new(),
                &mut incoming,
            )?;
            unanswered = Some((c, send, raw));
            phase("test_reply_withheld");
            if number != 2 {
                use iroh::Watcher;
                // Both local WebSockets are healthy while the peer has
                // stopped answering on a previously working connection.
                let (changed, change) = timeout(Duration::from_secs(4), a.route_change())
                    .await
                    .with_context(|| format!("no early route change for push {number}"))?;
                ensure!(matches!(change, Event::Connecting { scope: s } if s == scope));
                ensure!(changed == id);
                ensure!(matches!(a.peers[&id].flight, Some(Flight::Push(n)) if n == number));
                ensure!(!jobs.is_empty());
                for ep in [ea, eb] {
                    ensure!(
                        ep.home_relay_status()
                            .get()
                            .iter()
                            .any(|s| s.is_connected())
                    );
                }
                ensure!(a.selected(&scope, view)?.debt()? == 1);
            }
        } else if number == 3 {
            stalled = Some(eb.accept().await.context("first handshake")?);
            phase("test_handshake_withheld");
        }
        let c = if number == 1 {
            warm.clone()
        } else if matches!(number, 6 | 7) {
            previous.take().context("missing prepared link")?
        } else if let Some((c, _)) = rescued.as_ref() {
            c.clone()
        } else {
            eb.accept().await.context("missing standby")?.await?
        };
        let (mut send, mut recv) = c.accept_bi().await?;
        let raw = recv.read_to_end(MAX_BYTES + 4096).await?;
        if let Some((old, _, original)) = unanswered.as_ref() {
            ensure!(old.stable_id() != c.stable_id() && *original == raw);
            phase("test_exact_replay");
        }
        let answer = b.handle(&c, decode(&raw)?, &mut incoming)?;
        let matches = incoming
            .iter()
            .filter(|e| matches!(e,Event::Incoming{item,..} if item.number==number))
            .collect::<Vec<_>>();
        ensure!(
            matches.len() == 1
                && matches!(matches[0],Event::Incoming{item,..} if item.request==request && item.event_id==event_id)
        );
        ensure!(a.selected(&scope, view)?.debt()? == 1);
        if unanswered.is_some() {
            ensure!(matches!(
                answer,
                Response::Chat {
                    reply: Reply::Stored(_),
                    ..
                }
            ));
        } else {
            ensure!(matches!(
                answer,
                Response::Chat {
                    reply: Reply::Buffered,
                    ..
                }
            ));
        }
        send.write_all(&postcard::to_allocvec(&answer)?).await?;
        send.finish()?;
        let result = jobs.join_next().await.context("missing exchange")??;
        let Ok(transport::Completion::Reply((link, _))) = &result.result else {
            anyhow::bail!("missing response");
        };
        let link = link.clone();
        if number == 7 {
            ensure!(transport::selected(&link) == "direct");
        } else if number == 8 {
            ensure!(transport::selected(&link) == "relay");
        }
        let late = if number == 6 {
            // The Push reply is already queued. Let a signed Saved
            // receipt for the same original reach the owner first.
            ensure!(a.peers[&id].handover.is_none());
            Some(result)
        } else {
            a.complete(result, &mut out)?;
            None
        };
        if unanswered.is_none() {
            ensure!(a.selected(&scope, view)?.debt()? == 1);
            b.control(
                Command::Flush {
                    scope: scope.clone(),
                },
                false,
                Some(eb),
                &mut JoinSet::new(),
                &mut incoming,
            )?;
            let peer = b.peers.get(&id).context("missing contact")?;
            let receipt = peer
                .owner
                .as_ref()
                .context("missing history")?
                .range_receipt(number, number)?;
            a.handle(
                &link,
                Packet::Chat {
                    scope: id,
                    signature: peer.signature.clone(),
                    action: Action::Saved(receipt),
                },
                &mut out,
            )?;
        }
        if let Some(result) = late {
            ensure!(matches!(a.peers[&id].flight, Some(Flight::Superseded)));
            a.complete(result, &mut out)?;
            ensure!(a.peers[&id].stalled.is_none());
            ensure!(
                !out.iter()
                    .any(|e| matches!(e, Event::Buffered { number: 6, .. }))
            );
            phase("test_late_buffered_ignored");
        }
        ensure!(a.selected(&scope, view)?.debt()? == 0);
        ensure!(
            out.iter()
                .filter(|e| matches!(e,Event::Delivered{last,..} if *last==number))
                .count()
                == 1
        );
        drop(stalled);
        drop(unanswered);
        if matches!(number, 4 | 5 | 7) {
            previous = Some(c);
        }
    }
    tokio::join!(ip_a.close(), ip_b.close());
    for ep in [ea, eb] {
        ensure!(ep.metrics().socket.holepunch_attempts.get() == 0);
    }
    ensure!(
        incoming
            .iter()
            .filter(|e| matches!(e, Event::Incoming { .. }))
            .count()
            == LAST as usize
    );
    ensure!(jobs.is_empty());
    a.shutdown(None, false).await?;
    b.shutdown(None, false).await?;
    drop((a, b));
    tokio::try_join!(sa.close(), sb.close())?;
    for (dir, mine) in [(&left, true), (&right, false)] {
        let (mut node, sockets) = device::open(dir, false, network, false).await?;
        let peer = node
            .peers
            .get_mut(&id)
            .context("missing contact on reopen")?;
        let owner = peer.open(&node.database, &node.signer)?;
        ensure!(owner.debt()? == 0);
        for n in 1..=LAST {
            let row = owner.row(mine, n)?.0;
            ensure!(row.request == [n as u8; 16] && row.text == format!("test-{n}"));
        }
        node.shutdown(None, false).await?;
        sockets.close().await?;
    }
    phase("test_reopened");
    Ok(())
}

#[test]
#[ignore = "integration"]
fn direct_stalled_greeting_reply_and_dial() -> Result<()> {
    isolated(interrupted)
}

#[test]
#[ignore = "integration"]
fn direct_relay_home_loss_redials_other_server() -> Result<()> {
    dual_relay(RelayCase::Loss)
}

#[test]
#[ignore = "integration"]
fn direct_relay_different_homes() -> Result<()> {
    dual_relay(RelayCase::Distinct)
}

#[test]
#[ignore = "integration"]
fn direct_unanswered_stream_uses_other_relay() -> Result<()> {
    dual_relay(RelayCase::Silent)
}

enum RelayCase {
    Loss,
    Distinct,
    Silent,
}

fn dual_relay(case: RelayCase) -> Result<()> {
    use iroh::{EndpointAddr, RelayUrl, TransportAddr, Watcher};
    const TEST: &[u8] = transport::ALPN;

    async fn relay() -> Result<(Server, RelayUrl)> {
        let mut config = ServerConfig::default();
        config.relay = Some(local_relay_config()?);
        let server = Server::spawn(config).await?;
        let addr = server.http_addr().context("listener")?;
        ensure!(addr.ip().is_loopback());
        Ok((server, format!("http://{addr}/").parse()?))
    }

    async fn endpoint<const N: usize>(urls: [RelayUrl; N]) -> Result<Endpoint> {
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *bytes).map_err(|_| anyhow::anyhow!("random unavailable"))?;
        Ok(
            transport::builder(iroh::SecretKey::from_bytes(&bytes), TEST)
                .clear_ip_transports()
                .relay_mode(iroh::RelayMode::custom(urls))
                .bind()
                .await?,
        )
    }

    async fn echo(
        a: &Endpoint,
        b: &Endpoint,
        urls: Vec<RelayUrl>,
        byte: u8,
    ) -> Result<(Connection, Connection)> {
        let addr = EndpointAddr::from_parts(b.id(), urls.into_iter().map(TransportAddr::Relay));
        let client = async {
            let c = a.connect(addr, TEST).await?;
            let (mut send, mut recv) = c.open_bi().await?;
            send.write_all(&[byte]).await?;
            send.finish()?;
            ensure!(recv.read_to_end(1).await? == [byte]);
            Ok::<_, anyhow::Error>(c)
        };
        let server = async {
            let c = b.accept().await.context("no connection")?.await?;
            ensure!(c.remote_id() == a.id() && c.alpn() == TEST);
            let (mut send, mut recv) = c.accept_bi().await?;
            ensure!(recv.read_to_end(1).await? == [byte]);
            send.write_all(&[byte]).await?;
            send.finish()?;
            Ok::<_, anyhow::Error>(c)
        };
        tokio::try_join!(client, server)
    }

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let (first, x) = relay().await?;
            let (second, y) = relay().await?;
            let urls = [x.clone(), y.clone()];
            if !matches!(case, RelayCase::Loss) {
                ensure!(x != y);
                let a = endpoint([x.clone()]).await?;
                let b = endpoint([y.clone()]).await?;
                let result = timeout(transport::WAIT, async {
                    tokio::join!(a.online(), b.online());
                    let homes = || {
                        for (ep, own) in [(&a, &x), (&b, &y)] {
                            let status = ep.home_relay_status().get();
                            ensure!(status.iter().any(|s| s.is_connected() && s.url() == own));
                            ensure!(status.iter().all(|s| !s.is_connected() || s.url() == own));
                            ensure!(ep.bound_sockets().is_empty());
                        }
                        Ok::<_, anyhow::Error>(())
                    };
                    homes()?;
                    // Same permitted set as the product, distinct primary sockets.
                    let map = iroh::RelayMode::custom(urls.clone()).relay_map();
                    for (ep, other) in [(&a, &y), (&b, &x)] {
                        let cfg = map.get(other).context("relay config")?.clone();
                        ensure!(ep.insert_relay(other.clone(), cfg).await.is_none());
                    }
                    if matches!(case, RelayCase::Silent) {
                        // Reach both relays without giving the caller a second
                        // path to this peer before the silent exchange.
                        let witness = endpoint([x.clone()]).await?;
                        witness.online().await;
                        let warm = echo(&b, &witness, vec![x.clone()], 7).await?;
                        let target = EndpointAddr::new(b.id()).with_relay_url(y.clone());
                        let (c, s) = tokio::try_join!(
                            async { Ok::<_, anyhow::Error>(a.connect(target, TEST).await?) },
                            async {
                                Ok::<_, anyhow::Error>(
                                    b.accept().await.context("missing silent dial")?.await?,
                                )
                            }
                        )?;
                        relay_sample(&c, &s, 8).await?;
                        ensure!(c.stats().frame_rx.stream == 0 && c.stats().frame_tx.stream > 0);
                        ensure!(c.paths().iter().any(|p| p.is_selected()
                            && p.remote_addr() == &TransportAddr::Relay(y.clone())));
                        // Use the real visible-chat greeting path. Hold the
                        // first request open until the alternative has replied.
                        // Only the transport is under test here. The owner
                        // separately checks the contact proof before adoption.
                        let mut net = Network::internet();
                        net.relay_port = x.port();
                        net.second_relay_port = y.port();
                        ensure!(net.relay_port.is_some() && net.second_relay_port.is_some());
                        let route = Route {
                            ip: Ipv4Addr::UNSPECIFIED,
                            port: 1,
                            device: DeviceIdentity::generate()?.device_id(),
                            endpoint: *b.id().as_bytes(),
                        };
                        let packet = Packet::Chat {
                            scope: [9; 32],
                            action: Action::Hello,
                            signature: vec![8; 64],
                        };
                        let expected = postcard::to_allocvec(&packet)?;
                        let (_view, priority) =
                            tokio::sync::watch::channel(transport::Greeting::Visible);
                        let client = transport::attempt(
                            a.clone(),
                            net,
                            route,
                            Some(c.clone()),
                            packet,
                            false,
                            transport::Signals {
                                priority: Some(priority),
                                ..Default::default()
                            },
                        );
                        let reply = async {
                            let (held, mut original) = s.accept_bi().await?;
                            ensure!(original.read_to_end(4096).await? == expected);
                            let new = b.accept().await.context("missing alternative")?.await?;
                            ensure!(new.remote_id() == a.id() && new.alpn() == TEST);
                            let (mut send, mut rx) = new.accept_bi().await?;
                            ensure!(rx.read_to_end(4096).await? == expected);
                            send.write_all(&postcard::to_allocvec(&Response::Chat {
                                signature: vec![7; 64],
                                reply: Reply::Ready,
                            })?)
                            .await?;
                            send.finish()?;
                            Ok::<_, anyhow::Error>((new, held))
                        };
                        let (result, (server, _held)) = tokio::try_join!(client, reply)?;
                        let transport::Completion::Reply((
                            winner,
                            Response::Chat {
                                reply: Reply::Ready,
                                ..
                            },
                        )) = result
                        else {
                            anyhow::bail!("no greeting response");
                        };
                        ensure!(winner.stable_id() != c.stable_id());
                        let fresh = (winner, server);
                        for conn in [&fresh.0, &fresh.1] {
                            ensure!(
                                conn.paths().iter().any(|p| p.is_selected()
                                    && p.remote_addr() == &TransportAddr::Relay(x.clone())),
                                "second Initial reused unanswered relay"
                            );
                        }
                        // A late reply on the first connection is still possible.
                        relay_sample(&s, &c, 10).await?;
                        // Neither handshake is an answer. Make both requests
                        // reach the peer, then only reply on one leg. Test
                        // both orders, keeping the other stream silent.
                        for (primary_wins, awaiting_hello) in
                            [(true, false), (false, false), (false, true)]
                        {
                            let packet = Packet::Chat {
                                scope: [9; 32],
                                signature: vec![8; 64],
                                action: Action::Push(Envelope {
                                    number: 1,
                                    kind: 1,
                                    bytes: vec![11; 86],
                                }),
                            };
                            let original = postcard::to_allocvec(&packet)?;
                            let (notify, mut started) = tokio::sync::oneshot::channel();
                            let client = transport::attempt(
                                a.clone(),
                                net,
                                route,
                                awaiting_hello.then(|| c.clone()),
                                packet,
                                false,
                                transport::Signals {
                                    stalled: Some(transport::Standby {
                                        notify,
                                        incoming: None,
                                        awaiting_hello,
                                    }),
                                    ..Default::default()
                                },
                            );
                            let respond = async {
                                let one = if awaiting_hello {
                                    s.clone()
                                } else {
                                    b.accept().await.context("cold primary")?.await?
                                };
                                let (tx1, mut rx1) = one.accept_bi().await?;
                                ensure!(rx1.read_to_end(4096).await? == original);
                                // The caller must commit to a competing dial
                                // before the peer even processes the first Push.
                                if awaiting_hello {
                                    ensure!(matches!(started.try_recv(), Ok(None)));
                                }
                                let two = b.accept().await.context("cold backup")?.await?;
                                if awaiting_hello {
                                    let (mut tx, mut rx) = two.accept_bi().await?;
                                    ensure!(rx.id().index() == 0);
                                    ensure!(rx.read_to_end(4096).await? == transport::CHECK);
                                    tx.write_all(transport::CHECK).await?;
                                    tx.finish()?;
                                }
                                let (tx2, mut rx2) = two.accept_bi().await?;
                                ensure!(rx2.read_to_end(4096).await? == original);
                                let selected = |c: &Connection| {
                                    c.paths()
                                        .iter()
                                        .find(|p| p.is_selected())
                                        .map(|p| p.remote_addr().clone())
                                };
                                ensure!(selected(&one) != selected(&two), "repeated relay");
                                let (mut send, held, winner) = if primary_wins {
                                    (tx1, tx2, selected(&one))
                                } else {
                                    (tx2, tx1, selected(&two))
                                };
                                send.write_all(&postcard::to_allocvec(&Response::Chat {
                                    signature: vec![7; 64],
                                    reply: Reply::Buffered,
                                })?)
                                .await?;
                                send.finish()?;
                                Ok::<_, anyhow::Error>((one, two, held, winner))
                            };
                            let (reply, (_one, _two, _held, winner)) =
                                tokio::try_join!(client, respond)?;
                            let transport::Completion::Reply((
                                conn,
                                Response::Chat {
                                    reply: Reply::Buffered,
                                    ..
                                },
                            )) = reply
                            else {
                                anyhow::bail!("missing cold reply")
                            };
                            ensure!(conn.paths().iter().any(
                                |p| p.is_selected() && Some(p.remote_addr()) == winner.as_ref()
                            ));
                        }
                        drop(warm);
                        witness.close().await;
                        return Ok(());
                    }
                    for (caller, callee, byte) in [(&a, &b, 10), (&b, &a, 12)] {
                        let (c, s) = echo(caller, callee, urls.to_vec(), byte).await?;
                        relay_sample(&s, &c, byte + 1).await?;
                        homes()?;
                        phase("test_distinct_homes_reverse_ok");
                    }
                    Ok::<_, anyhow::Error>(())
                })
                .await;
                tokio::join!(a.close(), b.close());
                if matches!(case, RelayCase::Silent) && matches!(&result, Ok(Ok(()))) {
                    // A single-use invitation must survive competing transport
                    // checks without ever presenting two proposals to an owner.
                    let area = tempfile::tempdir()?;
                    let mut net = Network::internet();
                    net.relay_port = x.port();
                    net.second_relay_port = y.port();
                    ensure!(net.relay_port.is_some() && net.second_relay_port.is_some());
                    let scope =
                        establish(&area.path().join("a"), &area.path().join("b"), net).await?;
                    ensure!(!scope.is_empty());
                }
                tokio::try_join!(first.shutdown(), second.shutdown())?;
                return result.context("distinct homes")?;
            }
            let a = endpoint(urls.clone()).await?;
            let b = endpoint(urls).await?;
            timeout(Duration::from_secs(8), async {
                tokio::join!(a.online(), b.online());
            })
            .await
            .context("initial relay")?;
            let mut status = b.home_relay_status();
            let home = status
                .get()
                .into_iter()
                .find(|s| s.is_connected())
                .context("no home")?
                .url()
                .clone();
            let (lost, kept, fallback) = if home == x {
                (first, second, y)
            } else {
                ensure!(home == y);
                (second, first, x)
            };
            let old = timeout(transport::WAIT, echo(&a, &b, vec![home.clone()], 1))
                .await
                .context("initial echo")??;
            // Keep both old connection handles alive and don't notify either
            // endpoint of a network change or remove the failed URL from the map.
            lost.shutdown().await?;
            let result = timeout(transport::WAIT, async {
                while !status
                    .get()
                    .iter()
                    .any(|s| s.url() == &fallback && s.is_connected())
                {
                    status.updated().await?;
                }
                phase("test_home_replaced");
                let new = echo(&a, &b, vec![home, fallback.clone()], 2).await?;
                ensure!(new.0.stable_id() != old.0.stable_id());
                for c in [new.0, new.1] {
                    ensure!(c.paths().iter().any(|p| p.is_selected()
                        && p.remote_addr() == &TransportAddr::Relay(fallback.clone())));
                }
                for ep in [&a, &b] {
                    ensure!(ep.metrics().socket.holepunch_attempts.get() == 0);
                }
                Ok::<_, anyhow::Error>(())
            })
            .await;
            drop(old);
            tokio::join!(a.close(), b.close());
            kept.shutdown().await?;
            result.context("failover without wakeup")?
        })
}

#[test]
#[ignore = "integration"]
fn direct_saved_retry_after_failed_dial() -> Result<()> {
    isolated(receipt_retry)
}

#[test]
#[ignore = "integration"]
fn direct_selected_greeting_fallback() -> Result<()> {
    isolated(selected_greeting)
}

async fn selected_greeting(network: Network) -> Result<()> {
    let area = tempfile::tempdir()?;
    let (left, right) = (area.path().join("a"), area.path().join("b"));
    let scope = establish(&left, &right, network).await?;
    let id = parse(&scope)?;
    let (mut a, sa) = device::open(&left, false, network, true).await?;
    let (mut b, sb) = device::open(&right, false, network, true).await?;
    let ea = sa.endpoint().context("missing a")?;
    let eb = sb.endpoint().context("missing b")?;
    tokio::join!(ea.online(), eb.online());
    let mut jobs = JoinSet::new();
    let (mut out, mut incoming) = (vec![], vec![]);
    // Reopening the profile alone must leave this known peer idle. Make
    // the first selection, then switch away with its Hello still in flight.
    ensure!(a.schedule(Some(ea), &mut jobs, &mut out)?.is_none() && jobs.is_empty());
    let Event::Selected { view, .. } = a.control(
        Command::Select {
            scope: scope.clone(),
        },
        false,
        Some(ea),
        &mut jobs,
        &mut out,
    )?
    else {
        anyhow::bail!("first view")
    };
    a.schedule(Some(ea), &mut jobs, &mut out)?;
    a.control(
        Command::LeaveView { view },
        false,
        Some(ea),
        &mut jobs,
        &mut out,
    )?;
    let silent = eb.accept().await.context("startup")?.await?;
    let (held, mut rx) = silent.accept_bi().await?;
    let original = rx.read_to_end(MAX_BYTES + 4096).await?;
    ensure!(matches!(
        decode::<Packet>(&original)?,
        Packet::Chat {
            action: Action::Hello,
            ..
        }
    ));
    a.control(
        Command::Select {
            scope: scope.clone(),
        },
        false,
        Some(ea),
        &mut jobs,
        &mut out,
    )?;
    let bound = Duration::from_secs(5);
    for round in 0..3 {
        // Keep the unaccepted Initial last. When the client drops a
        // losing handshake, a late Initial can still be queued at accept().
        let mut slow = None;
        let mut stalled = None;
        if round != 0 {
            a.network_changed(true, &mut out)?;
            a.schedule(Some(ea), &mut jobs, &mut out)?;
            let first = eb.accept().await.context("handover")?;
            if round == 1 {
                slow = Some(first.await.context("slow primary")?);
            } else {
                stalled = Some(first);
            }
        }
        let recovered = timeout(bound, async {
            let second = eb.accept().await.context("missing fallback")?;
            let link = if let Some(first) = slow {
                // A failed alternative must leave a viable primary alive.
                second.refuse();
                phase("test_alternative_refused");
                first
            } else {
                second.await.context("fresh handshake")?
            };
            ensure!(!a.peers[&id].routes.reachable());
            ensure!(answer(&link, &mut b, &mut incoming).await? == original);
            let done = jobs.join_next().await.context("no greeting outcome")??;
            ensure!(matches!(done.result, Ok(transport::Completion::Reply(_))));
            a.complete(done, &mut out)?;
            Ok::<_, anyhow::Error>(link)
        })
        .await
        .with_context(|| format!("silent greeting reached ordinary wait, round {round}"))??;
        ensure!(a.peers[&id].routes.reachable() && jobs.is_empty());
        ensure!(a.schedule(Some(ea), &mut jobs, &mut out)?.is_none() && jobs.is_empty());
        drop((recovered, stalled));
    }
    ensure!(
        incoming
            .iter()
            .all(|e| !matches!(e, Event::Incoming { .. }))
    );
    drop((silent, held, rx, a, b));
    tokio::try_join!(sa.close(), sb.close())?;
    Ok(())
}

#[test]
#[ignore = "integration"]
fn direct_crossed_probe_uses_verified_return_path() -> Result<()> {
    isolated(crossed_probe)
}

async fn crossed_probe(network: Network) -> Result<()> {
    let area = tempfile::tempdir()?;
    let (left, right) = (area.path().join("a"), area.path().join("b"));
    let scope = establish(&left, &right, network).await?;
    let id = parse(&scope)?;
    let (mut a, sa) = device::open(&left, false, network, true).await?;
    let (mut b, sb) = device::open(&right, false, network, true).await?;
    let ea = sa.endpoint().context("missing a")?;
    let eb = sb.endpoint().context("missing b")?;
    tokio::join!(ea.online(), eb.online());
    let (mut ja, mut jb) = (JoinSet::new(), JoinSet::new());
    let (mut ao, mut bo) = (vec![], vec![]);
    a.control(Command::Select { scope }, false, Some(ea), &mut ja, &mut ao)?;
    a.schedule(Some(ea), &mut ja, &mut ao)?;
    let old = eb.accept().await.context("first")?.await?;
    answer(&old, &mut b, &mut bo).await?;
    a.complete(ja.join_next().await.context("initial")??, &mut ao)?;
    let stale = a.peers[&id].link.clone().context("cached relay")?;
    a.network_changed(true, &mut ao)?;
    a.schedule(Some(ea), &mut ja, &mut ao)?;
    ensure!(matches!(a.peers[&id].flight, Some(Flight::Probe(_))));
    let held = eb.accept().await.context("held")?.await?;
    let (tx, mut rx) = held.accept_bi().await?;
    let original = rx.read_to_end(MAX_BYTES + 4096).await?;
    ensure!(matches!(
        decode::<Packet>(&original)?,
        Packet::Chat {
            action: Action::Hello,
            ..
        }
    ));
    b.network_changed(true, &mut bo)?;
    // Both sides must actually request a connection. With no open view
    // B would correctly keep the dormant contact offline after roaming.
    b.control(
        Command::Select { scope: encode(&id) },
        false,
        Some(eb),
        &mut jb,
        &mut bo,
    )?;
    b.schedule(Some(eb), &mut jb, &mut bo)?;
    ensure!(jb.len() == 1 && matches!(b.peers[&id].flight, Some(Flight::Probe(_))));
    let incoming = ea.accept().await.context("crossed")?.await?;
    let mut readers = JoinSet::new();
    let (requests, mut pending) = mpsc::channel(2);
    answer(&incoming, &mut a, &mut ao).await?;
    b.complete_and_listen(
        jb.join_next().await.context("crossed Ready")??,
        &mut bo,
        &mut readers,
        &requests,
    )?;
    let RequestIn {
        fresh: _,
        link,
        packet,
        response,
    } = timeout(Duration::from_secs(4), pending.recv())
        .await?
        .context("no reverse probe")?;
    ensure!(postcard::to_allocvec(&packet)? == original);
    let reply = b.dispatch(&link, packet, &mut bo)?;
    ensure!(response.send(reply).is_ok());
    ensure!(
        a.complete(
            timeout(Duration::from_secs(1), ja.join_next())
                .await?
                .context("probe result")??,
            &mut ao
        )? == Some(id)
    );
    let peer = a.peers.get_mut(&id).context("contact")?;
    ensure!(peer.link.as_ref().context("live")?.stable_id() == incoming.stable_id());
    ensure!(peer.routes.reachable() && ja.is_empty() && peer.flight.is_none());
    // Isolate the selection rule for a Read when a previous outbound
    // relay would win the normal simultaneous-dial tie break.
    peer.link = Some(stale.clone());
    peer.flight = Some(Flight::Read);
    ensure!(
        peer.for_send([0; 32], network)
            .context("ordinary")?
            .stable_id()
            == stale.stable_id()
    );
    peer.read.replay_on = Some(incoming.stable_id());
    ensure!(
        peer.for_send([0; 32], network)
            .context("replay")?
            .stable_id()
            == incoming.stable_id()
    );
    readers.shutdown().await;
    drop((a, b, old, stale, held, tx, rx, incoming, link));
    tokio::try_join!(sa.close(), sb.close())?;
    Ok(())
}

#[test]
#[ignore = "integration"]
fn direct_idle_handover_retries_without_a_message() -> Result<()> {
    isolated(idle_handover)
}

async fn idle_handover(network: Network) -> Result<()> {
    let area = tempfile::tempdir()?;
    let (left, right) = (area.path().join("a"), area.path().join("b"));
    let scope = establish(&left, &right, network).await?;
    let id = parse(&scope)?;
    let (mut a, sa) = device::open(&left, false, network, true).await?;
    let (mut b, sb) = device::open(&right, false, network, true).await?;
    let ea = sa.endpoint().context("missing a")?;
    let eb = sb.endpoint().context("missing b")?;
    tokio::join!(ea.online(), eb.online());
    let mut jobs = JoinSet::new();
    let mut events = vec![];
    let mut incoming = vec![];
    a.control(
        Command::Select {
            scope: scope.clone(),
        },
        false,
        Some(ea),
        &mut jobs,
        &mut events,
    )?;
    a.schedule(Some(ea), &mut jobs, &mut events)?;
    // At startup a selected chat can be the first application exchange.
    // Refuse the initial QUIC dial, with no network-change event or send.
    ensure!(matches!(a.peers[&id].flight, Some(Flight::Hello)));
    eb.accept().await.context("startup greeting")?.refuse();
    let failed = jobs.join_next().await.context("startup outcome")??;
    ensure!(failed.result.is_err());
    a.complete(failed, &mut events)?;
    let retry = a
        .schedule(Some(ea), &mut jobs, &mut events)?
        .context("selected chat stranded after failed startup greeting")?;
    ensure!(jobs.is_empty() && !a.peers[&id].routes.reachable());
    tokio::time::sleep_until(retry.into()).await;
    a.schedule(Some(ea), &mut jobs, &mut events)?;
    ensure!(matches!(a.peers[&id].flight, Some(Flight::Probe(_))));
    let warm = eb.accept().await.context("initial greeting")?.await?;
    answer(&warm, &mut b, &mut incoming).await?;
    a.complete(
        jobs.join_next().await.context("initial reply")??,
        &mut events,
    )?;
    ensure!(a.peers[&id].routes.reachable());
    a.network_changed(false, &mut events)?;
    a.network_changed(true, &mut events)?;
    a.schedule(Some(ea), &mut jobs, &mut events)?;
    ensure!(matches!(a.peers[&id].flight, Some(Flight::Probe(_))));
    eb.accept().await.context("first probe")?.refuse();
    let failed = jobs.join_next().await.context("no failure")??;
    ensure!(failed.result.is_err());
    a.complete(failed, &mut events)?;
    ensure!(!a.peers[&id].routes.reachable());
    events.clear();
    // Nothing else happens on either side. The owner needs a wake-up of its own.
    let at = a
        .schedule(Some(ea), &mut jobs, &mut events)?
        .context("idle chat stranded after failed handover probe")?;
    ensure!(jobs.is_empty() && events.is_empty());
    tokio::time::sleep_until(at.into()).await;
    a.schedule(Some(ea), &mut jobs, &mut events)?;
    ensure!(matches!(a.peers[&id].flight, Some(Flight::Probe(_))));
    let recovered = eb.accept().await.context("retry")?.await?;
    let body = answer(&recovered, &mut b, &mut incoming).await?;
    ensure!(matches!(
        decode::<Packet>(&body)?,
        Packet::Chat {
            action: Action::Hello,
            ..
        }
    ));
    a.complete(
        jobs.join_next().await.context("retry response")??,
        &mut events,
    )?;
    ensure!(matches!(
        events.as_slice(),
        [Event::Connecting { .. }, Event::Path { kind: "relay", .. }]
    ));
    ensure!(a.peers[&id].routes.reachable() && b.peers[&id].routes.reachable());
    ensure!(a.schedule(Some(ea), &mut jobs, &mut events)?.is_none() && jobs.is_empty());
    // Only the other computer moves. No local adapter event, command, or
    // message will wake us after the last authenticated path closes.
    recovered.close(0u32.into(), b"moving");
    ensure!(matches!(
        timeout(Duration::from_secs(3), a.route_change()).await?.1,
        Event::Unavailable { scope: s } if s == scope
    ));
    events.clear();
    let at = a
        .schedule(Some(ea), &mut jobs, &mut events)?
        .context("lost last route left the open chat stranded")?;
    ensure!(jobs.is_empty() && events.is_empty());
    tokio::time::sleep_until(at.into()).await;
    a.schedule(Some(ea), &mut jobs, &mut events)?;
    let replacement = eb.accept().await.context("replacement")?.await?;
    let body = answer(&replacement, &mut b, &mut incoming).await?;
    ensure!(matches!(
        decode::<Packet>(&body)?,
        Packet::Chat {
            action: Action::Hello,
            ..
        }
    ));
    a.complete(
        jobs.join_next().await.context("replacement reply")??,
        &mut events,
    )?;
    ensure!(a.peers[&id].routes.reachable());
    ensure!(a.schedule(Some(ea), &mut jobs, &mut events)?.is_none() && jobs.is_empty());
    // Immediate repeated disconnects must not sustain infinite redials.
    replacement.close(0u32.into(), b"flap");
    ensure!(matches!(
        timeout(Duration::from_secs(3), a.route_change()).await?.1,
        Event::Unavailable { scope: s } if s == scope
    ));
    ensure!(a.schedule(Some(ea), &mut jobs, &mut events)?.is_none() && jobs.is_empty());
    drop(replacement);
    // Fail the next batch without sleeping through the backoffs. A permanently
    // unavailable peer must not turn a handover into a periodic presence poll.
    a.network_changed(true, &mut events)?;
    for delay in [1, 2, 4, 0] {
        let peer = a.peers.get_mut(&id).context("contact")?;
        peer.flight = Some(Flight::Probe(peer.probe.take().context("missing probe")?));
        let now = Instant::now();
        a.complete(
            Outcome {
                scope: Some(id),
                serial: a.network_epoch,
                result: Err(anyhow::anyhow!("simulated offline")),
            },
            &mut events,
        )?;
        let next = a.schedule(Some(ea), &mut jobs, &mut events)?;
        ensure!(jobs.is_empty());
        if delay == 0 {
            ensure!(next.is_none() && a.peers[&id].probe.is_none());
        } else {
            let delay = Duration::from_secs(delay);
            ensure!(next.is_some_and(|t| t >= now + delay && t <= Instant::now() + delay));
        }
    }
    a.refine_network()?;
    ensure!(a.peers[&id].probe.is_some());
    let view = a.selected.context("missing view")?.1;
    a.control(
        Command::LeaveView { view },
        false,
        Some(ea),
        &mut jobs,
        &mut events,
    )?;
    ensure!(a.schedule(Some(ea), &mut jobs, &mut events)?.is_none() && jobs.is_empty());
    ensure!(a.peers[&id].probe.is_none());
    a.shutdown(None, false).await?;
    b.shutdown(None, false).await?;
    drop((warm, recovered, a, b));
    tokio::try_join!(sa.close(), sb.close())?;
    Ok(())
}

fn isolated<F: Future<Output = Result<()>>>(test: impl FnOnce(Network) -> F) -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut config = ServerConfig::default();
            config.relay = Some(local_relay_config()?);
            let relay = Server::spawn(config).await?;
            let addr = relay.http_addr().context("listener")?;
            ensure!(addr.ip().is_loopback());
            let mut network = Network::internet();
            network.relay_port = Some(addr.port());
            let result = timeout(Duration::from_secs(22), test(network)).await;
            relay.shutdown().await?;
            result.context("stalled exchanges timed out")?
        })
}

async fn receipt_retry(network: Network) -> Result<()> {
    let area = tempfile::tempdir()?;
    let (left, right) = (area.path().join("a"), area.path().join("b"));
    let scope = establish(&left, &right, network).await?;
    let id = parse(&scope)?;
    let (mut a, sa) = device::open(&left, false, network, true).await?;
    let (mut b, sb) = device::open(&right, false, network, true).await?;
    let ea = sa.endpoint().context("missing a")?;
    let eb = sb.endpoint().context("missing b")?;
    tokio::join!(ea.online(), eb.online());
    let mut jobs = JoinSet::new();
    let mut incoming = vec![];
    let mut out = vec![];
    for (node, ep) in [(&mut a, ea), (&mut b, eb)] {
        ensure!(node.peers[&id].active);
        node.control(
            Command::Select {
                scope: scope.clone(),
            },
            false,
            Some(ep),
            &mut jobs,
            &mut out,
        )?;
        // Exercise the first Push without a preceding greeting.
        node.peers.get_mut(&id).context("missing contact")?.hello = false;
    }
    let view = a.selected.context("no view")?.1;
    let v = b.selected.context("no view")?.1;
    let issue = |index: u8, view| Command::Send {
        view,
        scope: scope.clone(),
        request: encode(&[index; 16]),
        text: format!("test-{index}"),
    };
    a.control(issue(1, view), false, Some(ea), &mut jobs, &mut out)?;
    a.schedule(Some(ea), &mut jobs, &mut out)?;
    let ab = eb.accept().await.context("a to b")?.await?;
    answer(&ab, &mut b, &mut incoming).await?;
    a.complete(jobs.join_next().await.context("buffered")??, &mut out)?;
    ensure!(a.selected(&scope, view)?.debt()? == 1);
    // Both sides can now use this connection. Close it before injecting
    // a refused fresh receipt dial, then lose the reply on its replacement.
    ab.close(0u32.into(), b"test receipt redial");
    a.peers[&id]
        .link
        .as_ref()
        .context("first dial")?
        .closed()
        .await;
    let flush = || Command::Flush {
        scope: scope.clone(),
    };
    b.control(flush(), false, Some(eb), &mut jobs, &mut incoming)?;
    b.schedule(Some(eb), &mut jobs, &mut incoming)?;
    ensure!(matches!(b.peers[&id].flight, Some(Flight::Saved(1, 1))));
    let first = ea.accept().await.context("receipt dial")?;
    b.control(issue(2, v), false, Some(eb), &mut jobs, &mut incoming)?;
    first.refuse();
    let refusal = jobs.join_next().await.context("refused")??;
    ensure!(refusal.result.is_err());
    b.complete(refusal, &mut incoming)?;
    phase("test_receipt_dial_refused");
    ensure!(
        b.peers[&id].saved == Some((1, 1)),
        "lost receipt after failed dial"
    );
    // A reply must make progress even while the receipt is cooling down.
    b.schedule(Some(eb), &mut jobs, &mut incoming)?;
    ensure!(matches!(b.peers[&id].flight, Some(Flight::Push(1))));
    let ba = ea.accept().await.context("b to a")?.await?;
    answer(&ba, &mut a, &mut out).await?;
    b.complete(jobs.join_next().await.context("reply")??, &mut incoming)?;
    ensure!(a.selected(&scope, view)?.debt()? == 1);
    b.schedule(Some(eb), &mut jobs, &mut incoming)?;
    ensure!(matches!(b.peers[&id].flight, Some(Flight::Saved(1, 1))));
    answer(&ba, &mut a, &mut out).await?;
    b.complete(jobs.join_next().await.context("retry")??, &mut incoming)?;
    ensure!(a.selected(&scope, view)?.debt()? == 0);
    phase("test_saved_on_reply_link");
    a.control(flush(), false, Some(ea), &mut jobs, &mut out)?;
    a.schedule(Some(ea), &mut jobs, &mut out)?;
    ensure!(matches!(a.peers[&id].flight, Some(Flight::Saved(1, 1))));
    // Drop the reply after applying Saved. The repeated proof must be
    // idempotent and retry independently of any outgoing message debt.
    let replaced = b.peers[&id].link.clone().context("replacement")?;
    let (_hold, mut read) = replaced.accept_bi().await?;
    let proof = read.read_to_end(MAX_BYTES + 4096).await?;
    b.handle(&replaced, decode(&proof)?, &mut incoming)?;
    ensure!(b.selected(&scope, v)?.debt()? == 0);
    replaced.close(0u32.into(), b"test");
    let lost = jobs.join_next().await.context("lost reply")??;
    ensure!(lost.result.is_err());
    a.complete(lost, &mut out)?;
    let at = a
        .schedule(Some(ea), &mut jobs, &mut out)?
        .context("missing receipt-only timer")?;
    ensure!(jobs.is_empty());
    tokio::time::sleep_until(at.into()).await;
    a.schedule(Some(ea), &mut jobs, &mut out)?;
    ensure!(matches!(a.peers[&id].flight, Some(Flight::Saved(1, 1))));
    let again = eb.accept().await.context("retry alone")?.await?;
    ensure!(answer(&again, &mut b, &mut incoming).await? == proof);
    a.complete(
        jobs.join_next().await.context("retry alone completed")??,
        &mut out,
    )?;
    phase("test_exact_saved_after_lost_reply");
    for (owner, ep, events) in [(&mut a, ea, &mut out), (&mut b, eb, &mut incoming)] {
        ensure!(
            events
                .iter()
                .filter(|e| matches!(
                    e,
                    Event::Delivered {
                        first: 1,
                        last: 1,
                        ..
                    }
                ))
                .count()
                == 1
        );
        ensure!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Incoming { .. }))
                .count()
                == 1
        );
        ensure!(owner.schedule(Some(ep), &mut jobs, events)?.is_none() && jobs.is_empty());
        owner.shutdown(None, false).await?;
    }
    drop((a, b));
    tokio::try_join!(sa.close(), sb.close())?;
    for dir in [&left, &right] {
        let (mut node, sockets) = device::open(dir, false, network, false).await?;
        let owner = node
            .peers
            .get_mut(&id)
            .context("no peer")?
            .open(&node.database, &node.signer)?;
        ensure!(owner.debt()? == 0);
        ensure!(owner.row(true, 1)?.0.request != owner.row(false, 1)?.0.request);
        node.shutdown(None, false).await?;
        sockets.close().await?;
    }
    phase("test_receipt_reopened");
    Ok(())
}

#[test]
#[ignore = "integration"]
fn direct_duplex_prefers_incoming_ip() -> Result<()> {
    isolated(duplex)
}

async fn duplex(network: Network) -> Result<()> {
    let area = tempfile::tempdir()?;
    let (left, right) = (area.path().join("a"), area.path().join("b"));
    let scope = establish(&left, &right, network).await?;
    let id = parse(&scope)?;
    let (mut a, sa) = device::open(&left, false, network, true).await?;
    let (mut b, sb) = device::open(&right, false, network, true).await?;
    let ea = sa.endpoint().context("missing a")?;
    let eb = sb.endpoint().context("missing b")?;
    tokio::join!(ea.online(), eb.online());
    let (mut ja, mut jb) = (JoinSet::new(), JoinSet::new());
    let (mut ao, mut bo) = (vec![], vec![]);
    let mut readers = JoinSet::new();
    let (ta, mut ra) = mpsc::channel(4);
    let (tb, mut rb) = mpsc::channel(4);
    for (node, ep, jobs, events) in [
        (&mut a, ea, &mut ja, &mut ao),
        (&mut b, eb, &mut jb, &mut bo),
    ] {
        node.control(
            Command::Select {
                scope: scope.clone(),
            },
            false,
            Some(ep),
            jobs,
            events,
        )?;
    }
    // B already has a working outbound relay. A subsequently reaches B directly.
    b.schedule(Some(eb), &mut jb, &mut bo)?;
    let relay = ea.accept().await.context("relay")?.await?;
    answer(&relay, &mut a, &mut ao).await?;
    b.complete_and_listen(
        jb.join_next().await.context("relay response")??,
        &mut bo,
        &mut readers,
        &tb,
    )?;
    ensure!(transport::selected(&relay) == "relay");
    let ((ip_a, _), (ip_b, _)) = tokio::try_join!(
        transport::bind(ea.secret_key().clone(), Network::local(), 0),
        transport::bind(eb.secret_key().clone(), Network::local(), 0)
    )?;
    let addr = iroh::EndpointAddr::new(ip_b.id()).with_ip_addr(ip_b.bound_sockets()[0]);
    let (links, _rx) = mpsc::channel(1);
    let client = async { Ok::<_, anyhow::Error>(ip_a.connect(addr, relay.alpn()).await?) };
    let server = async {
        let incoming = ip_b.accept().await.context("IP")?;
        let tx = tb.clone();
        readers.spawn(async move {
            let _ = transport::accept(incoming, network, tx, links).await;
        });
        Ok::<_, anyhow::Error>(())
    };
    let (dial, ()) = tokio::try_join!(client, server)?;
    ensure!(transport::selected(&dial) == "direct");
    a.peers.get_mut(&id).context("a")?.link = Some(dial.clone());
    a.schedule(Some(ea), &mut ja, &mut ao)?;
    let greeting = rb.recv().await.context("greeting")?;
    let accepted = greeting.link.clone();
    ensure!(accepted.side() == iroh::endpoint::Side::Server);
    ensure!(matches!(
        greeting.packet,
        Packet::Chat {
            action: Action::Hello,
            ..
        }
    ));
    let response = b.dispatch(&accepted, greeting.packet, &mut bo)?;
    ensure!(greeting.response.send(response).is_ok());
    a.complete_and_listen(
        ja.join_next().await.context("greeting reply")??,
        &mut ao,
        &mut readers,
        &ta,
    )?;
    ensure!(
        b.peers[&id]
            .for_send(b.local.endpoint, network)
            .context("preferred")?
            .stable_id()
            == accepted.stable_id()
    );
    ensure!(matches!(
        bo.last(),
        Some(Event::Path { kind: "direct", .. })
    ));
    ensure!(relay.close_reason().is_none());
    // Both authenticated directions can seed a future reconnect, including
    // the inbound path that replaced B's still-healthy outgoing relay.
    for (node, peer) in [(&mut a, &ip_b), (&mut b, &ip_a)] {
        let routes = &mut node.peers.get_mut(&id).context("peer")?.routes;
        ensure!(
            routes.take_recent(network, *peer.id().as_bytes()) == Some(peer.bound_sockets()[0])
        );
    }
    // Simultaneous streams in both directions. No more Endpoint::accept.
    for round in 0..3 {
        for (n, node, ep, jobs, events) in [
            (1, &mut a, ea, &mut ja, &mut ao),
            (2, &mut b, eb, &mut jb, &mut bo),
        ] {
            let view = node.selected.context("view")?.1;
            let cmd = match round {
                0 => Command::Send {
                    view,
                    scope: scope.clone(),
                    request: encode(&[n; 16]),
                    text: format!("duplex-{n}"),
                },
                1 => Command::Flush {
                    scope: scope.clone(),
                },
                _ => {
                    let item = events
                        .iter()
                        .find_map(|e| {
                            if let Event::Incoming { item, .. } = e {
                                Some(item)
                            } else {
                                None
                            }
                        })
                        .context("incoming")?;
                    ensure!(item.text == format!("duplex-{}", 3 - n));
                    node.expose(&scope, item);
                    Command::Seen {
                        scope: scope.clone(),
                        view,
                        number: 1,
                        event_id: item.event_id.clone(),
                    }
                }
            };
            node.control(cmd, false, Some(ep), jobs, events)?;
            node.schedule(Some(ep), jobs, events)?;
            ensure!(jobs.len() == 1);
        }
        let (ar, br) = tokio::join!(ra.recv(), rb.recv());
        for (node, r, c, events) in [
            (&mut a, ar, &dial, &mut ao),
            (&mut b, br, &accepted, &mut bo),
        ] {
            let r = r.context("request")?;
            ensure!(
                r.link.stable_id() == c.stable_id() && transport::selected(&r.link) == "direct"
            );
            ensure!(matches!(
                (round, &r.packet),
                (
                    0,
                    Packet::Chat {
                        action: Action::Push(_),
                        ..
                    }
                ) | (
                    1,
                    Packet::Chat {
                        action: Action::Saved(_),
                        ..
                    }
                ) | (
                    2,
                    Packet::Chat {
                        action: Action::Read { through: 1, .. },
                        ..
                    }
                )
            ));
            let res = node.dispatch(&r.link, r.packet, events)?;
            ensure!(r.response.send(res).is_ok());
        }
        for (node, jobs, events, tx) in [
            (&mut a, &mut ja, &mut ao, &ta),
            (&mut b, &mut jb, &mut bo, &tb),
        ] {
            let done = jobs.join_next().await.context("reply")??;
            ensure!(done.result.is_ok());
            node.complete_and_listen(done, events, &mut readers, tx)?;
        }
        phase("test_duplex_same_ip_streams");
    }
    for (node, events) in [(&mut a, &mut ao), (&mut b, &mut bo)] {
        ensure!(
            node.selected(&scope, node.selected.context("view")?.1)?
                .debt()?
                == 0
        );
        ensure!(
            events
                .iter()
                .filter(|e| matches!(e, Event::PeerRead { through: 1, .. }))
                .count()
                == 1
        );
        ensure!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Incoming { .. }))
                .count()
                == 1
        );
        ensure!(
            events
                .iter()
                .filter(|e| matches!(
                    e,
                    Event::Delivered {
                        first: 1,
                        last: 1,
                        ..
                    }
                ))
                .count()
                == 1
        );
    }
    // B moves. A's outgoing IP still claims to be direct while B's new
    // authenticated Hello arrives over a relay. Keep the old stream silent
    // after application, and never accept another dial on either endpoint.
    b.network_changed(true, &mut bo)?;
    b.schedule(Some(eb), &mut jb, &mut bo)?;
    let returning = ea.accept().await.context("returning relay")?.await?;
    let hello = answer(&returning, &mut a, &mut ao).await?;
    ensure!(matches!(
        decode::<Packet>(&hello)?,
        Packet::Chat {
            action: Action::Hello,
            ..
        }
    ));
    b.complete_and_listen(
        jb.join_next().await.context("returning Hello")??,
        &mut bo,
        &mut readers,
        &tb,
    )?;
    let standby = b.peers[&id].link.clone().context("returning client")?;
    ensure!(transport::selected(&standby) == "relay");
    a.control(
        Command::Send {
            view: a.selected.context("view")?.1,
            scope: scope.clone(),
            request: encode(&[3; 16]),
            text: "handover".to_owned(),
        },
        false,
        Some(ea),
        &mut ja,
        &mut ao,
    )?;
    a.schedule(Some(ea), &mut ja, &mut ao)?;
    let silent = rb.recv().await.context("previous IP request")?;
    ensure!(silent.link.stable_id() == accepted.stable_id());
    let original = postcard::to_allocvec(&silent.packet)?;
    ensure!(matches!(
        silent.packet,
        Packet::Chat {
            action: Action::Push(_),
            ..
        }
    ));
    b.dispatch(&silent.link, silent.packet, &mut bo)?;
    let (_, change) = timeout(Duration::from_secs(4), a.route_change()).await?;
    ensure!(
        matches!(change, Event::Path { kind: "relay", .. }),
        "lost authenticated return route on stalled IP"
    );
    let retry = timeout(Duration::from_secs(2), rb.recv())
        .await?
        .context("no reverse push")?;
    ensure!(retry.link.stable_id() == standby.stable_id());
    ensure!(postcard::to_allocvec(&retry.packet)? == original);
    let reply = b.dispatch(&retry.link, retry.packet, &mut bo)?;
    ensure!(retry.response.send(reply).is_ok());
    a.complete_and_listen(
        ja.join_next().await.context("return reply")??,
        &mut ao,
        &mut readers,
        &ta,
    )?;
    ensure!(
        a.peers[&id]
            .link
            .as_ref()
            .context("return link")?
            .stable_id()
            == returning.stable_id()
    );
    ensure!(
        bo.iter()
            .filter(|e| matches!(e, Event::Incoming { .. }))
            .count()
            == 2
    );
    drop(silent.response);
    // Both parallel Hellos have been authenticated, but the second
    // arrival loses at the client. A Push already sent on it must move
    // back to the first one without a new dial or a new chat item.
    let (loser, late) = tokio::try_join!(
        transport::connect(eb, network, b.peers[&id].contact.remote, false, None),
        async { Ok::<_, anyhow::Error>(ea.accept().await.context("late Hello")?.await?) },
    )?;
    let packet = Packet::Chat {
        scope: id,
        signature: b.peers[&id].signature.clone(),
        action: Action::Hello,
    };
    a.handle(&late, packet, &mut ao)?;
    a.schedule(Some(ea), &mut ja, &mut ao)?;
    let (_send, mut rx) = loser.accept_bi().await?;
    let raw = rx.read_to_end(MAX_BYTES + 4096).await?;
    ensure!(matches!(
        decode::<Packet>(&raw)?,
        Packet::Chat {
            action: Action::Push(_),
            ..
        }
    ));
    loser.close(0u32.into(), b"lost parallel Hello");
    let fallback = timeout(Duration::from_secs(3), rb.recv())
        .await?
        .context("no sibling replay")?;
    ensure!(fallback.link.stable_id() == standby.stable_id());
    ensure!(postcard::to_allocvec(&fallback.packet)? == raw);
    let response = b.dispatch(&fallback.link, fallback.packet, &mut bo)?;
    ensure!(fallback.response.send(response).is_ok());
    a.complete_and_listen(
        ja.join_next().await.context("sibling response")??,
        &mut ao,
        &mut readers,
        &ta,
    )?;
    ensure!(
        a.peers[&id]
            .link
            .as_ref()
            .is_some_and(|c| c.stable_id() == returning.stable_id())
    );
    ensure!(
        bo.iter()
            .filter(|e| matches!(e, Event::Incoming { .. }))
            .count()
            == 2
    );
    // A queued reverse request from the old network must not revive the link.
    let packet = Packet::Chat {
        scope: id,
        signature: b.peers[&id].signature.clone(),
        action: Action::Hello,
    };
    a.network_changed(false, &mut ao)?;
    a.network_changed(true, &mut ao)?;
    ensure!(a.dispatch(&dial, packet, &mut ao).is_err());
    readers.shutdown().await;
    a.shutdown(None, false).await?;
    b.shutdown(None, false).await?;
    drop((a, b, accepted, dial, relay));
    tokio::join!(ip_a.close(), ip_b.close());
    tokio::try_join!(sa.close(), sb.close())?;
    Ok(())
}

#[test]
#[ignore = "integration"]
fn direct_thousand_quiet_contacts_one_view() -> Result<()> {
    isolated(|network| async move {
        let area = tempfile::tempdir()?;
        let (left, right) = (area.path().join("a"), area.path().join("b"));
        let scope = establish(&left, &right, network).await?;
        let id = parse(&scope)?;
        let (mut a, sa) = device::open(&left, false, network, true).await?;
        let (mut b, sb) = device::open(&right, false, network, true).await?;
        let ea = sa.endpoint().context("missing client")?;
        let eb = sb.endpoint().context("missing server")?;
        tokio::join!(ea.online(), eb.online());
        // One real, reopened SQLCipher pair plus 999 dormant routing
        // entries. No extra accounts or setup traffic for the idle peers.
        let template = a.peers[&id].contact;
        for i in 1u32..1000 {
            let mut contact = template;
            contact.scope[31] ^= 1;
            contact.remote.endpoint[31] ^= 1;
            contact.scope[..4].copy_from_slice(&i.to_be_bytes());
            contact.remote.endpoint[..4].copy_from_slice(&i.to_be_bytes());
            ensure!(
                a.peers
                    .insert(contact.scope, Peer::new(contact, true, network, false))
                    .is_none()
            );
        }
        let mut jobs = JoinSet::new();
        let mut out = Vec::new();
        let mut other = Vec::new();
        for switch in [false, true] {
            if switch {
                a.network_changed(true, &mut out)?;
            }
            ensure!(out.is_empty(), "idle contacts emitted a route update");
            ensure!(a.schedule(Some(ea), &mut jobs, &mut out)?.is_none() && jobs.is_empty());
            ensure!(
                a.peers.len() == 1000
                    && a.peers
                        .values()
                        .all(|p| p.signature.is_empty() && p.owner.is_none() && p.link.is_none())
            );
        }
        let Event::Selected { view, .. } = a.control(
            Command::Select {
                scope: scope.clone(),
            },
            false,
            Some(ea),
            &mut jobs,
            &mut out,
        )?
        else {
            anyhow::bail!("selection")
        };
        a.schedule(Some(ea), &mut jobs, &mut out)?;
        ensure!(
            jobs.len() == 1 && a.peers.values().filter(|p| !p.signature.is_empty()).count() == 1
        );
        let remote = eb.accept().await.context("selected chat")?.await?;
        answer(&remote, &mut b, &mut other).await?;
        ensure!(a.complete(jobs.join_next().await.context("greeting")??, &mut out)? == Some(id));
        let conn = a.peers[&id].link.clone().context("live")?;
        // The open chat is pinned locally. The remote idle expiry is
        // intentional and must not arm a background reconnection burst.
        let later = Instant::now() + Duration::from_secs(180);
        a.retire_idle(later, &mut out);
        ensure!(conn.close_reason().is_none());
        b.retire_idle(later, &mut other);
        let _ = conn.closed().await;
        ensure!(conn.close_reason().as_ref().is_some_and(pool::released));
        let (lost, event) = a.route_change().await;
        ensure!(
            lost == id
                && matches!(event, Event::Unavailable { .. })
                && a.peers[&id].probe.is_none()
        );
        a.control(
            Command::LeaveView { view },
            false,
            Some(ea),
            &mut jobs,
            &mut out,
        )?;
        a.schedule(Some(ea), &mut jobs, &mut out)?;
        ensure!(jobs.is_empty());
        a.control(
            Command::Select { scope },
            false,
            Some(ea),
            &mut jobs,
            &mut out,
        )?;
        a.schedule(Some(ea), &mut jobs, &mut out)?;
        ensure!(jobs.len() == 1);
        let resumed = eb.accept().await.context("reopened chat")?.await?;
        answer(&resumed, &mut b, &mut other).await?;
        ensure!(a.complete(jobs.join_next().await.context("reconnected")??, &mut out)? == Some(id));
        a.shutdown(None, false).await?;
        b.shutdown(None, false).await?;
        tokio::try_join!(sa.close(), sb.close())?;
        Ok(())
    })
}

async fn answer(c: &Connection, node: &mut Node, events: &mut Vec<Event>) -> Result<Vec<u8>> {
    let (mut send, mut recv) = c.accept_bi().await?;
    let bytes = recv.read_to_end(MAX_BYTES + 4096).await?;
    let response = node.handle(c, decode(&bytes)?, events)?;
    send.write_all(&postcard::to_allocvec(&response)?).await?;
    send.finish()?;
    Ok(bytes)
}
