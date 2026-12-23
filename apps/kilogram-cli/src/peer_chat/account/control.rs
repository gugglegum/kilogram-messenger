use super::*;
use std::time::Instant;
#[derive(Default)]
struct LocatorCache {
    imported: BTreeMap<String, String>,
    exported: BTreeMap<String, String>,
    issues: BTreeMap<String, Instant>,
    scoped: Vec<(String, EndpointAddr)>,
}
impl LocatorCache {
    fn issue(&mut self, id: &str, boundary: &str, error: &anyhow::Error) {
        if std::env::var("KILOGRAM_TEST_ACCOUNT_STAGES").is_ok_and(|v| v == "1")
            && self
                .issues
                .get(id)
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(10))
        {
            eprintln!("account_locator_{boundary}_failed {error:#}");
            self.issues.insert(id.into(), Instant::now());
        }
    }
}

fn refresh(host: &Host, endpoint: &Endpoint, cache: &mut LocatorCache) -> Result<()> {
    match super::scoped_fresh::destinations(host) {
        Ok(destinations) => cache.scoped = destinations,
        Err(error) => cache.issue("scoped", "scope_catalogue", &error),
    }
    cache.scoped.retain(|(id, _)| !id.starts_with("device/"));
    match super::scoped_advance::destination(host) {
        Ok(Some((offer, address))) => cache.scoped.push((format!("device/{offer}"), address)),
        Ok(None) => (),
        Err(error) => cache.issue("scoped-device", "scope_advance_catalogue", &error),
    }
    for (id, pair) in host.snapshot()? {
        if host.scoped_enabled.load(Ordering::Acquire)
            && let Err(error) = super::scoped_upgrade::progress(host, &id, &pair) {
            cache.issue(&id, "scope_progress", &error);
        }
        let Ok(mut l) = pair.local.try_lock() else {
            continue;
        };
        l.public.address = Some(endpoint.addr());
        if !l.ready {
            continue;
        }
        let scoped = match super::scoped_control::export(host, &id, &pair) {
            Ok(notice) => notice,
            Err(error) => {
                cache.issue(&id, "scope_export", &error);
                None
            }
        };
        if l.public.scoped != scoped {
            l.public.scoped = scoped;
            host.changes.notify_one();
        }
        let setup = l.setup.as_ref().context("Scoped Setup")?;
        let raw: Result<Vec<_>> = setup
            .record
            .contexts
            .iter()
            .map(|c| {
                let target = ContextRef3 {
                    relationship: id.clone(),
                    context: c.clone(),
                };
                let value = host
                    .client
                    .blocking(json!({"op":"export-locator","target":target}))?;
                artifact::unhex(value["raw"].as_str().context("Own signed locator")?, 8192)
            })
            .collect();
        if let Err(error) = &raw {
            cache.issue(&id, "export", error);
        }
        if let Ok(raw) = raw {
            let fingerprint = hash(&raw.concat());
            let raw: [Vec<u8>; 2] = raw
                .try_into()
                .map_err(|_| anyhow::anyhow!("Two locator scopes"))?;
            if cache.exported.get(&id) != Some(&fingerprint) {
                let envelope =
                    kilogram_first_dialog::locator_artifact::Envelope::create(setup, raw);
                if let Err(error) = &envelope {
                    cache.issue(&id, "envelope", error);
                }
                if let Ok(envelope) = envelope {
                    let encoded = URL_SAFE_NO_PAD.encode(envelope.encode()?);
                    if l.public.locators.as_ref() != Some(&encoded) {
                        l.public.locators = Some(encoded);
                        host.changes.notify_one();
                    }
                    cache.exported.insert(id.clone(), fingerprint);
                }
            }
        }
        if let Some(encoded) = l.incoming.take() {
            // Both signatures/scopes/routes are checked before either import.
            let result = (|| -> Result<()> {
                ensure!(encoded.len() <= 64 * 1024, "Locator encoding cap");
                let raw = URL_SAFE_NO_PAD.decode(encoded)?;
                let digest = hash(&raw);
                if cache.imported.get(&id) == Some(&digest) {
                    return Ok(());
                }
                let envelope = kilogram_first_dialog::locator_artifact::Envelope::decode(&raw)?;
                let setup = l.setup.as_ref().context("Scoped Setup")?;
                let raw = envelope.validate(setup, true)?;
                for (slot, raw) in raw.into_iter().enumerate() {
                    let target = ContextRef3 {
                        relationship: id.clone(),
                        context: setup.record.contexts[slot].clone(),
                    };
                    host.client.blocking(
                        json!({"op":"import-locator","target":target,"raw":artifact::hex(&raw)}),
                    )?;
                }
                cache.imported.insert(id.clone(), digest);
                Ok(())
            })();
            // Invalid or stale input never removes the last valid native route.
            if let Err(error) = result {
                cache.issue(&id, "import", &error);
                continue;
            }
        }
    }
    Ok(())
}

async fn incoming(
    host: Arc<Host>,
    endpoint: Endpoint,
    incoming: iroh::endpoint::Incoming,
) -> Result<()> {
    let connection = timeout(Duration::from_secs(10), incoming).await??;
    let _close = ControlConnection(connection.clone());
    control_route(&connection, host.policy, &host.ui, "server").await?;
    if connection.alpn() == super::scoped_upgrade::ALPN {
        ensure!(host.scoped_enabled.load(Ordering::Acquire), "Контекстная идентичность недоступна");
        return super::scoped_upgrade::serve(host, &connection).await;
    }
    if connection.alpn() == super::scoped_fresh::ALPN {
        ensure!(host.scoped_enabled.load(Ordering::Acquire), "Контекстная идентичность недоступна");
        return super::scoped_fresh::serve(host, &connection).await;
    }
    if connection.alpn() == super::scoped_advance::ALPN {
        ensure!(host.scoped_enabled.load(Ordering::Acquire), "Контекстная идентичность недоступна");
        return super::scoped_advance::serve(host, &connection).await;
    }
    ensure!(connection.alpn() == ALPN, "Control ALPN");
    let peer = connection.remote_id();
    let (mut send, mut recv) = timeout(Duration::from_secs(10), connection.accept_bi()).await??;
    let request: Request = serde_json::from_slice(&receive(&mut recv).await?)?;
    ensure!(request.version == 1, "Control request version");
    let address = endpoint.addr();
    let response = tokio::task::spawn_blocking(move || -> Result<Public> {
        let mut selected = None;
        // Fixed four-entry scan: only a matching capability yields this pair's
        // Public. No catalogue or another pair is sent to the remote endpoint.
        for (id, pair) in host.snapshot()? {
            let l = pair
                .local
                .lock()
                .map_err(|_| anyhow::anyhow!("Contact unavailable"))?;
            let matches = same_token(&request.token, &l.state.token);
            drop(l);
            if matches {
                ensure!(selected.is_none(), "Ambiguous invitation capability");
                selected = Some((id, pair));
            }
        }
        let (id, pair) = selected.context("Invalid invitation capability")?;
        {
            let mut l = pair
                .local
                .lock()
                .map_err(|_| anyhow::anyhow!("Contact unavailable"))?;
            ensure!(!host.ui.stop.load(Ordering::Acquire), "Closing");
            ensure!(
                l.state
                    .peer
                    .as_deref()
                    .is_none_or(|id| id == peer.to_string()),
                "Invitation already bound"
            );
            l.public.address = Some(address);
        }
        if let Some(public) = request.public {
            host.update(&id, &pair, peer, public)
        } else {
            Ok(pair
                .local
                .lock()
                .map_err(|_| anyhow::anyhow!("Contact unavailable"))?
                .public
                .clone())
        }
    })
    .await??;
    timeout(Duration::from_secs(10), respond(&mut send, &response)).await??;
    let _ = timeout(Duration::from_secs(5), send.stopped()).await;
    Ok(())
}

async fn outgoing(
    host: Arc<Host>,
    id: &str,
    pair: Arc<Pair>,
    endpoint: Endpoint,
    discovery: Option<Arc<local_discovery::Shared>>,
) -> Result<()> {
    let (peer, token, public, saved, relay) = {
        let mut l = pair
            .local
            .lock()
            .map_err(|_| anyhow::anyhow!("Contact unavailable"))?;
        let Some(peer) = &l.state.peer else {
            return Ok(());
        };
        let peer: EndpointId = peer.parse()?;
        l.public.address = Some(endpoint.addr());
        (
            peer,
            l.state.token.clone(),
            l.public.clone(),
            l.state.peer_address.clone(),
            l.state.relay.clone(),
        )
    };
    let address = discovery
        .as_ref()
        .and_then(|d| d.address(peer))
        .or(saved)
        .unwrap_or(EndpointAddr::new(peer));
    let address = if host.policy == RoutePolicy::DirectOnly {
        host.check_fixture_control_peer(&address)?;
        address
    } else {
        address.with_relay_url(relay.parse()?)
    };
    let public = host
        .ui
        .network(exchange(
            &endpoint,
            address.clone(),
            token.clone(),
            Some(public),
            host.policy,
            &host.ui,
        ))
        .await?;
    let id = id.to_owned();
    let (to_update, updated_id, current_pair) = (host.clone(), id.clone(), pair.clone());
    tokio::task::spawn_blocking(move || to_update.update(&updated_id, &current_pair, peer, public)).await??;
    if host.scoped_enabled.load(Ordering::Acquire) {
        super::scoped_upgrade::sync(host, id, pair, &endpoint, address, token).await?;
    }
    Ok(())
}

pub(super) async fn run(host: Arc<Host>, network: account_network::HostNetwork) -> Result<()> {
    let result = run_open(host.clone(), network).await;
    // Include errors before the central loop (e.g. discovery initialization).
    // Wake human/foreground waits and close any endpoint already published.
    host.ui.stop.store(true, Ordering::Release);
    let cleanup = async {
        let endpoint = host
            .endpoint
            .lock()
            .map_err(|_| anyhow::anyhow!("Account endpoint"))?
            .take();
        if let Some(endpoint) = endpoint {
            endpoint.close().await;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    match (result, cleanup) {
        (Err(primary), Err(cleanup)) => {
            Err(primary.context(format!("Separate control cleanup failure: {cleanup:#}")))
        }
        (Err(primary), Ok(())) => Err(primary),
        (Ok(()), cleanup) => cleanup,
    }
}

async fn run_open(host: Arc<Host>, network: account_network::HostNetwork) -> Result<()> {
    let mut warned = false;
    let endpoint = loop {
        if host.ui.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        match host
            .ui
            .network(async {
                let builder = if host.policy == RoutePolicy::DirectOnly {
                    use iroh::{endpoint::presets, endpoint::{NetReportConfig, PortmapperConfig}};
                    Endpoint::builder(presets::Minimal)
                        .clear_address_lookup()
                        .clear_ip_transports()
                        .clear_relay_transports()
                        .portmapper_config(PortmapperConfig::Disabled)
                        .net_report_config(NetReportConfig::minimal())
                        .bind_addr("127.0.0.1:0".parse::<std::net::SocketAddr>()?)?
                        .secret_key(SecretKey::from_bytes(&kilogram_runtime_ipc::ordered2::id(&network.key)?))
                        .alpns(vec![ALPN.to_vec()])
                } else {
                    availability::builder_for(&network.key, &network.relay, host.policy, host.ui.diagnostic_input())?
                };
                Ok(builder.bind().await?)
            })
            .await
        {
            Ok(endpoint) => break endpoint,
            Err(error) if availability::retryable(&error) => {
                if !warned {
                    host.ui.emit("network_unavailable","Сеть пока не запущена. Каталог и локальная история доступны; подключение повторяется автоматически.",json!({"boundary":"control-bind","retry_seconds":1}));
                    warned = true;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(error) if error.is::<UserClosed>() => return Ok(()),
            Err(error) => {
                host.ui.stop.store(true, Ordering::Release);
                return Err(error);
            }
        }
    };
    drop(network);
    if host.scoped_enabled.load(Ordering::Acquire) {
        endpoint.set_alpns(vec![ALPN.to_vec(), super::scoped_upgrade::ALPN.to_vec(),
            super::scoped_fresh::ALPN.to_vec(), super::scoped_advance::ALPN.to_vec()]);
    }
    *host
        .endpoint
        .lock()
        .map_err(|_| anyhow::anyhow!("Account endpoint"))? = Some(endpoint.clone());
    host.ui.emit(
        "network_ready",
        "Сеть запущена. Связь с сохранёнными собеседниками восстанавливается автоматически.",
        json!({"boundary":"control-bind"}),
    );
    for (id, pair) in host.snapshot()? {
        display::emit_invitation(&host, &id, &pair, &endpoint)?;
    }
    if std::env::var_os("KILOGRAM_TEST_PEER_NO_EXTERNAL_LOOKUP").is_some() {
        host.ui.emit("control_endpoint","Локальный диагностический endpoint.",json!({"endpoint_id":endpoint.id().to_string(),"addresses":endpoint.addr().ip_addrs().map(ToString::to_string).collect::<Vec<_>>(),"external_lookup":false}));
    }
    let discovery = if host.policy == RoutePolicy::Auto {
        Some(local_discovery::Discovery::start_many(
            endpoint.clone(),
            Vec::new(),
            host.ui.clone(),
        )?)
    } else {
        None
    };
    let shared = discovery.as_ref().map(|d| d.shared.clone());
    let mut active = tokio::task::JoinSet::new();
    let mut running = std::collections::BTreeSet::new();
    let mut due = BTreeMap::<String, Instant>::new();
    let mut cache = LocatorCache::default();
    let mut last_refresh = Instant::now() - Duration::from_secs(2);
    let mut rotation = 0usize;
    let mut scoped_rotation = 0usize;
    let mut scoped_first = true;
    let mut last_error = None::<Instant>;
    let result=async {
        while !host.ui.stop.load(Ordering::Acquire) {
            let pairs=host.snapshot()?;
            // Confirmed cancellation can remove an unresolved invitation.
            // Per-window caches do not retain its obsolete context forever.
            due.retain(|id,_|pairs.iter().any(|(current,_)|current==id)
                || cache.scoped.iter().any(|(current,_)|current==id));
            cache.imported.retain(|id,_|pairs.iter().any(|(current,_)|current==id));
            cache.exported.retain(|id,_|pairs.iter().any(|(current,_)|current==id));
            cache.issues.retain(|id,_|pairs.iter().any(|(current,_)|current==id));
            if last_refresh.elapsed()>=Duration::from_secs(1) {
                let work=host.clone();let ep=endpoint.clone();
                cache=tokio::task::spawn_blocking(move ||->Result<_>{refresh(&work,&ep,&mut cache)?;Ok(cache)}).await??;
                last_refresh=Instant::now();
            }
            if let Some(shared)=&shared {
                let mut saved=pairs.iter().filter_map(|(_,p)|p.local.try_lock().ok()?.state.peer.as_ref()?.parse::<EndpointId>().ok()).collect::<std::collections::BTreeSet<_>>();
                // A scoped contact can have no Legacy control record. Keep
                // the one active device exchange eligible for the existing
                // bounded rediscovery of its exact, pinned endpoint.
                if saved.len() < 4
                    && let Some((_, address)) = cache.scoped.iter().find(|(id, _)| id.starts_with("device/"))
                {
                    saved.insert(address.id);
                }
                shared.expect_many(saved.into_iter().map(|id|(id,Some(host.changes.clone()))).collect())?;
            }
            // One bounded round-robin scheduling turn, shared with incoming
            // exchanges. Acquire before spawn; each relationship at most one.
            for use_scope in [scoped_first, !scoped_first] {
                let ready = |id: &String| !running.contains(id) && due.get(id).is_none_or(|at| Instant::now() >= *at);
                if use_scope {
                    let Some(index) = (0..cache.scoped.len()).map(|offset| (scoped_rotation + offset) % cache.scoped.len())
                        .find(|&index| ready(&cache.scoped[index].0)) else { continue };
                    let Ok(permit) = host.permits.try_outgoing() else { break };
                    let (id, address) = cache.scoped[index].clone();
                    scoped_rotation = (index + 1) % cache.scoped.len();
                    scoped_first = false;
                    running.insert(id.clone());
                    due.insert(id.clone(), Instant::now() + Duration::from_secs(1));
                    let discovered = shared.as_ref().and_then(|lookup| lookup.address(address.id));
                    let (host, endpoint) = (host.clone(), endpoint.clone());
                    active.spawn(async move {
                        let _permit = permit;
                        let result = if let Some(offer) = id.strip_prefix("device/") {
                            let address = match discovered {
                                Some(current) => current.with_addrs(address.addrs.into_iter()
                                    .filter(|item| matches!(item, iroh::TransportAddr::Relay(_)))),
                                None => address,
                            };
                            super::scoped_advance::sync(host, endpoint, offer.to_owned(), address).await
                        } else {
                            super::scoped_fresh::sync(host, endpoint, id.clone(), address).await
                        };
                        (Some(id), result)
                    });
                } else {
                    let Some(index) = (0..pairs.len()).map(|offset| (rotation + offset) % pairs.len())
                        .find(|&index| ready(&pairs[index].0)) else { continue };
                    let Ok(permit) = host.permits.try_outgoing() else { break };
                    let (id, pair) = pairs[index].clone();
                    rotation = (index + 1) % pairs.len();
                    scoped_first = true;
                    running.insert(id.clone());
                    due.insert(id.clone(), Instant::now() + Duration::from_secs(1));
                    let (host, endpoint, shared) = (host.clone(), endpoint.clone(), shared.clone());
                    active.spawn(async move {
                        let _permit = permit;
                        let result = outgoing(host, &id, pair, endpoint, shared).await;
                        (Some(id), result)
                    });
                }
            }
            tokio::select! {
                done=active.join_next(),if !active.is_empty()=>{
                    if let Some(done)=done {
                        let (id,result)=done?;if let Some(id)=id {running.remove(&id);}
                        if let Err(error)=result && std::env::var("KILOGRAM_TEST_ACCOUNT_STAGES").is_ok_and(|v|v=="1")
                            && last_error.is_none_or(|at|at.elapsed()>=Duration::from_secs(10)) {
                            eprintln!("account_control_attempt_failed {error:#}");last_error=Some(Instant::now());
                        }
                    }
                }
                connection=endpoint.accept(),if host.permits.incoming_available()=>{
                    let Some(connection)=connection else {
                        ensure!(host.ui.stop.load(Ordering::Acquire),"Account control endpoint closed unexpectedly");
                        break;
                    };
                    let Some(connection)=kilogram_transport_iroh::retry_unvalidated_incoming(connection) else {continue};
                    // An initial UI exchange may claim a slot between the
                    // select guard and this branch. Exhaustion is refusal,
                    // not an account-fatal error or an unbudgeted handshake.
                    let Ok(permit)=host.permits.incoming() else {connection.refuse();continue};
                    let (host,endpoint)=(host.clone(),endpoint.clone());
                    active.spawn(async move {let _permit=permit;(None,incoming(host,endpoint,connection).await)});
                }
                _=host.changes.notified()=>{}
                _=tokio::time::sleep(Duration::from_millis(50))=>{}
            }
        }
        Ok::<_,anyhow::Error>(())
    }.await;
    host.ui.stop.store(true, Ordering::Release);
    *host
        .endpoint
        .lock()
        .map_err(|_| anyhow::anyhow!("Account endpoint"))? = None;
    let discovery = if let Some(service) = discovery {
        service.close().await
    } else {
        Ok(())
    };
    endpoint.close().await;
    // Transport closure wakes pending IO. Accepted blocking signer work is
    // joined, not silently detached by aborting its async waiter.
    while let Some(done) = active.join_next().await {
        let (_id, _attempt) = done?;
    }
    result.and(discovery)
}
