//! Actual admitted TLS leases: a locator belongs to one context, whereas
//! authority/consent policy and endpoint-incarnation replacement remain global.
use super::*;

#[tokio::test]
async fn usable_peer_locator_scope_current_locator_interrupts_stale_dial() -> Result<()> {
    let mut pair = Actors2::new(false).await?;
    let blackhole = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    // A valid signed but currently unreachable peer advertisement. Only this
    // disposable UDP socket receives its packets; it never completes TLS.
    let unreachable =
        iroh::EndpointAddr::new(pair.endpoints[1].id()).with_ip_addr(blackhole.local_addr()?);
    let obsolete = pair.handles[1]
        .call(move |owner| owner.rotate_locator(0, [2; 32], &unreachable))
        .await?;
    pair.handles[0]
        .call(move |owner| owner.import_locator(0, obsolete))
        .await?;
    pair.handles[0].diagnostics = Arc::new(Counters::new(true));
    let mut tasks = tokio::task::JoinSet::new();
    let (stop, stopping) = tokio::sync::watch::channel(false);
    for node in 0..2 {
        start_transport(
            &mut tasks,
            &pair.handles[node],
            &pair.endpoints[node],
            None,
            &[0],
            None,
            stopping.clone(),
        );
    }
    let result = async {
        let mut packet = vec![0; 65536];
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let (size, _) = blackhole.recv_from(&mut packet).await?;
                if size >= 1200 && packet[0] & 0x80 != 0 {
                    return Ok::<_, anyhow::Error>(());
                }
            }
        })
        .await
        .context("actual stale dial did not reach blackhole")??;
        ensure!(pair.handles[0].diagnostics.snapshot()["slots"][0]["stage"] == "connect");
        let current = pair.endpoints[1].addr();
        let replacement = pair.handles[1]
            .call(move |owner| owner.rotate_locator(0, [2; 32], &current))
            .await?;
        let started = Instant::now();
        pair.handles[0]
            .call(move |owner| owner.import_locator(0, replacement))
            .await?;
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let mut live = true;
                for handle in &pair.handles {
                    live &= handle
                        .call(|owner| {
                            let s = owner.snapshot(0)?;
                            Ok(owner.live_lease(0, &s).is_ok())
                        })
                        .await?;
                }
                if live {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("current locator waited behind stale TLS/connect deadline")??;
        println!(
            "CURRENT_LOCATOR actual_stale_connect_cancelled=true new_tls_admitted_ms={}",
            started.elapsed().as_millis()
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    for handle in &pair.handles {
        handle.stop.store(true, Ordering::Release);
    }
    stop.send_replace(true);
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    for endpoint in &pair.endpoints {
        endpoint.close().await;
    }
    let closed = pair.handles.each_ref().map(|h| h.resources.snapshot());
    println!("CURRENT_LOCATOR closed={}", serde_json::to_string(&closed)?);
    ensure!(
        closed.iter().all(
            |r| r["connections"] == 0 && r["peak_connections"].as_u64().is_some_and(|n| n <= 2)
        )
    );
    result
}

#[tokio::test]
async fn usable_peer_locator_scope_abandoned_initials_do_not_block_current_peer() -> Result<()> {
    let mut pair = Actors2::new(false).await?;
    let destination = pair.endpoints[1]
        .addr()
        .ip_addrs()
        .find(|address| address.ip().is_loopback())
        .copied()
        .context("fixture loopback listener")?;
    let proxy = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    let route = transport::RouteConfig2 {
        policy: kilogram_transport_iroh::RoutePolicy::DirectOnly,
        bind: Some("127.0.0.1:0".parse()?),
        relay: None,
    };
    let mut initials = Vec::new();
    for _ in 0..2 {
        let client = transport::bind(&route).await?;
        let source_port = client
            .addr()
            .ip_addrs()
            .next()
            .context("capture client port")?
            .port();
        let remote =
            iroh::EndpointAddr::new(pair.endpoints[1].id()).with_ip_addr(proxy.local_addr()?);
        let dial = tokio::spawn({
            let client = client.clone();
            async move { client.connect(remote, &kilogram_transport_iroh::ordered2::event_alpn(wire::ALPN)).await }
        });
        let captured = tokio::time::timeout(Duration::from_secs(3), async {
            let mut buffer = vec![0; 65536];
            loop {
                let (size, source) = proxy.recv_from(&mut buffer).await?;
                if source.port() == source_port && size >= 1200 && buffer[0] & 0x80 != 0 {
                    return Ok::<_, anyhow::Error>(buffer[..size].to_vec());
                }
            }
        })
        .await;
        dial.abort();
        let _ = dial.await;
        tokio::time::timeout(Duration::from_secs(10), client.close())
            .await
            .context("close isolated capture client")?;
        initials.push(captured.context("capture actual QUIC Initial")??);
    }
    ensure!(
        initials[0] != initials[1],
        "two independent abandoned TLS attempts"
    );
    // These are actual encrypted QUIC Initials from already closed test clients.
    // The fixture forwards no reply and cannot complete address validation/TLS.
    for initial in &initials {
        proxy.send_to(initial, destination).await?;
    }
    pair.handles[1].diagnostics = Arc::new(Counters::new(true));
    let mut tasks = tokio::task::JoinSet::new();
    let (stop, stopping) = tokio::sync::watch::channel(false);
    for node in 0..2 {
        start_transport(
            &mut tasks,
            &pair.handles[node],
            &pair.endpoints[node],
            None,
            &[0, 1],
            None,
            stopping.clone(),
        );
    }
    let started = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut live = true;
            for handle in &pair.handles {
                live &= handle
                    .call(|owner| {
                        for c in 0..2 {
                            let s = owner.snapshot(c)?;
                            if owner.live_lease(c, &s).is_err() {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    })
                    .await?;
            }
            if live {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("current peer blocked behind abandoned TLS Initials")
    .and_then(|r| r);
    let admission_ms = started.elapsed().as_millis();
    let resources = pair.handles.each_ref().map(|h| h.resources.snapshot());
    let listener = pair.handles[1].diagnostics.snapshot();
    for handle in &pair.handles {
        handle.stop.store(true, Ordering::Release);
    }
    stop.send_replace(true);
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    for endpoint in &pair.endpoints {
        endpoint.close().await;
    }
    let closed = pair.handles.each_ref().map(|h| h.resources.snapshot());
    println!(
        "ABANDONED_INITIALS admission_ms={} total_ms={} resources={} listener={} closed={}",
        admission_ms,
        started.elapsed().as_millis(),
        serde_json::to_string(&resources)?,
        listener,
        serde_json::to_string(&closed)?
    );
    ensure!(
        closed.iter().all(|r| r["connections"] == 0),
        "test transport resources not released"
    );
    result?;
    ensure!(
        resources
            .iter()
            .all(|r| r["peak_connections"].as_u64().is_some_and(|n| n <= 2)),
        "transport quota changed"
    );
    ensure!(
        listener["counters"]["ListenerAddressRetry"]
            .as_u64()
            .is_some_and(|n| n >= 2),
        "unvalidated Initials reached TLS work"
    );
    Ok(())
}

#[tokio::test]
async fn usable_peer_locator_scope_closed_route_refuses_without_deadline_wait() -> Result<()> {
    let mut pair = Actors2::new(false).await?;
    pair.connect(0).await?;
    let connection = pair.connections[0].clone();
    kilogram_transport_iroh::await_route_policy(
        &connection,
        kilogram_transport_iroh::RoutePolicy::DirectOnly,
        Duration::from_secs(2),
    )
    .await?;
    let waiting = Instant::now();
    ensure!(
        kilogram_transport_iroh::await_route_policy(
            &connection,
            kilogram_transport_iroh::RoutePolicy::RelayOnly,
            Duration::from_millis(150),
        )
        .await
        .is_err(),
        "direct connection satisfied RelayOnly"
    );
    ensure!(waiting.elapsed() >= Duration::from_millis(150));
    connection.close(0u32.into(), b"obsolete locator fixture");
    let started = Instant::now();
    let result = kilogram_transport_iroh::await_route_policy(
        &connection,
        kilogram_transport_iroh::RoutePolicy::RelayOnly,
        Duration::from_secs(2),
    )
    .await;
    ensure!(result.is_err(), "closed connection satisfied route policy");
    ensure!(
        started.elapsed() < Duration::from_millis(500),
        "closed connection retained route wait until deadline: {:?}",
        started.elapsed()
    );
    ensure!(
        kilogram_transport_iroh::await_route_policy(
            &connection,
            kilogram_transport_iroh::RoutePolicy::DirectOnly,
            Duration::from_secs(2),
        )
        .await
        .is_err(),
        "closed direct path was reported usable"
    );
    Ok(())
}

async fn connected_pair() -> Result<Actors2> {
    let mut pair = Actors2::new(false).await?;
    pair.connect(0).await?;
    pair.connect(1).await?;
    Ok(pair)
}

#[tokio::test]
async fn usable_peer_locator_scope_own_rotation_preserves_other_live_context() -> Result<()> {
    let pair = connected_pair().await?;
    let address = pair.endpoints[0].addr();
    pair.handles[0]
        .call(move |owner| {
            let before = owner.leases[0].clone().context("real context0 lease")?;
            let changed = owner.leases[1].clone().context("real context1 lease")?;
            let policy = owner.repository.profile()?.policy_generation;
            owner.rotate_locator(1, [1; 32], &address)?;
            let after = owner.leases[0]
                .as_ref()
                .context("unrelated lease closed by locator rotation")?;
            ensure!(
                Arc::ptr_eq(&before.valid, &after.valid)
                    && before.binding == after.binding
                    && before.generation == after.generation
                    && before.deadline == after.deadline
                    && before.wall_deadline == after.wall_deadline,
                "unrelated lease replaced or extended"
            );
            ensure!(owner.repository.profile()?.policy_generation == policy);
            let snapshot = owner.snapshot(0)?;
            owner.live_lease(0, &snapshot)?;
            ensure!(
                !changed.valid.load(Ordering::Acquire) && owner.leases[1].is_none(),
                "changed-context stale lease survived"
            );
            ensure!(
                owner.stats.packet_attempts == 0,
                "locator maintenance invoked Native"
            );
            Ok(())
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn usable_peer_locator_scope_peer_update_and_refusal_preserve_other_context() -> Result<()> {
    let pair = connected_pair().await?;
    // A real authorized peer signs a newer descriptor. The test deliberately
    // does not mutate B first: that would close A's sockets before A is tested.
    let replacement = pair.handles[1]
        .call(|owner| {
            let snapshot = owner.snapshot(1)?;
            let mut fields = wire::ParsedRuntimeLocator2::parse(
                snapshot
                    .spec
                    .own_locator
                    .as_deref()
                    .context("own locator")?,
            )?
            .fields()
            .clone();
            fields.revision += 1;
            Ok(wire::ParsedRuntimeLocator2::sign(fields, &owner.device)?
                .raw()
                .to_vec())
        })
        .await?;
    pair.handles[0]
        .call(move |owner| {
            let before = owner.leases[0].clone().context("real context0 lease")?;
            let changed = owner.leases[1].clone().context("real context1 lease")?;
            let mut invalid = replacement.clone();
            let last = invalid.last_mut().context("signed locator")?;
            *last ^= 1;
            let generation = owner.repository.generation();
            ensure!(owner.import_locator(1, invalid).is_err());
            ensure!(
                owner.repository.generation() == generation
                    && owner.leases[0].is_some()
                    && owner.leases[1].is_some()
                    && before.valid.load(Ordering::Acquire)
                    && changed.valid.load(Ordering::Acquire)
            );
            owner.import_locator(1, replacement.clone())?;
            let after = owner.leases[0]
                .as_ref()
                .context("unrelated lease closed by peer locator update")?;
            ensure!(
                Arc::ptr_eq(&before.valid, &after.valid)
                    && before.binding == after.binding
                    && before.generation == after.generation
                    && before.deadline == after.deadline
                    && before.wall_deadline == after.wall_deadline,
                "unrelated lease replaced or extended"
            );
            let snapshot = owner.snapshot(0)?;
            owner.live_lease(0, &snapshot)?;
            ensure!(!changed.valid.load(Ordering::Acquire) && owner.leases[1].is_none());
            let generation = owner.repository.generation();
            owner.import_locator(1, replacement)?;
            ensure!(
                owner.repository.generation() == generation,
                "duplicate locator committed again"
            );
            ensure!(owner.stats.packet_attempts == 0);
            Ok(())
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn usable_peer_locator_scope_global_policy_and_incarnation_still_close_both() -> Result<()> {
    let pair = connected_pair().await?;
    let actor = &pair.artifacts[1];
    let wall = now()?;
    let body = a([
        u(2),
        b(actor.c),
        b(actor.credentials[0].cert_ref()),
        b(actor.credentials[1].cert_ref()),
        u(1),
        u(2),
        wire::Origin::Fresh.value(),
        u(1),
        u(wall.saturating_sub(30)),
        u(wall + 3600),
    ]);
    let message = wire::signing_bytes(wire::CONSENT, &body, 4096)?;
    let renewed = wire::encode(
        &a([
            body,
            b(actor.roots[0].sign(&message)),
            b(actor.roots[1].sign(&message)),
        ]),
        4096,
    )?;
    pair.handles[0]
        .call(move |owner| {
            let tokens = owner
                .leases
                .each_ref()
                .map(|lease| lease.as_ref().map(|l| l.valid.clone()));
            let old = owner.snapshot(1)?.spec.consent;
            let expected = wire::hash(b"kg:od2:consent\0", &old);
            owner.import_consent(1, renewed, expected, false)?;
            ensure!(
                owner.leases.iter().all(Option::is_none)
                    && tokens
                        .iter()
                        .all(|t| t.as_ref().is_some_and(|t| !t.load(Ordering::Acquire))),
                "global consent policy left an old lease usable"
            );
            Ok(())
        })
        .await?;
    drop(pair);
    let pair = connected_pair().await?;
    let address = pair.endpoints[0].addr();
    pair.handles[0]
        .call(move |owner| {
            let tokens = owner
                .leases
                .each_ref()
                .map(|lease| lease.as_ref().map(|l| l.valid.clone()));
            owner.rotate_locator(1, [99; 32], &address)?;
            ensure!(
                owner.leases.iter().all(Option::is_none)
                    && tokens
                        .iter()
                        .all(|t| t.as_ref().is_some_and(|t| !t.load(Ordering::Acquire))),
                "new endpoint incarnation kept an old lease"
            );
            Ok(())
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn usable_peer_locator_scope_changed_locator_releases_pending_admission() -> Result<()> {
    let mut pair = Actors2::new(false).await?;
    pair.connect(0).await?;
    let before = pair.handles[0]
        .call(|owner| {
            Ok(owner.leases[0]
                .clone()
                .context("unrelated context0 lease")?)
        })
        .await?;
    let (client, server) = tokio::try_join!(
        async {
            Ok::<_, anyhow::Error>(
                pair.endpoints[0]
                    .connect(pair.endpoints[1].addr(), &kilogram_transport_iroh::ordered2::event_alpn(wire::ALPN))
                    .await?,
            )
        },
        async {
            Ok::<_, anyhow::Error>(
                pair.endpoints[1]
                    .accept()
                    .await
                    .context("actual TLS incoming")?
                    .await?,
            )
        },
    )?;
    let binding = transport::binding(&client, *pair.endpoints[0].id().as_bytes(), true)?;
    let pending = client.clone();
    let (generation, _, _) = pair.handles[0]
        .call(move |owner| {
            owner.begin_admission(
                1,
                pending,
                binding,
                Instant::now() + Duration::from_secs(15),
                None,
                None,
            )
        })
        .await?;
    pair.connections.push(client.clone());
    pair.connections.push(server);
    let address = pair.endpoints[0].addr();
    let replacement = pair.handles[0]
        .call(move |owner| {
            let next = owner.rotate_locator(1, [1; 32], &address)?;
            ensure!(
                owner.admission_proof(1, generation).is_err(),
                "old locator transcript advanced"
            );
            Ok(next)
        })
        .await?;
    pair.handles[1]
        .call(move |owner| owner.import_locator(1, replacement))
        .await?;
    let retry = Instant::now();
    pair.connect(1).await.map_err(|error| {
        anyhow::anyhow!("fresh TLS retry blocked by stale admission: {error:#}")
    })?;
    ensure!(
        retry.elapsed() < Duration::from_secs(5),
        "fresh attempt waited for old admission deadline"
    );
    ensure!(
        client.close_reason().is_some(),
        "obsolete pending TLS connection was left open"
    );
    pair.handles[0]
        .call(move |owner| {
            let after = owner.leases[0]
                .as_ref()
                .context("unrelated context0 lease lost")?;
            ensure!(
                Arc::ptr_eq(&before.valid, &after.valid)
                    && before.deadline == after.deadline
                    && before.binding == after.binding
                    && before.valid.load(Ordering::Acquire)
            );
            let snapshot = owner.snapshot(0)?;
            owner.live_lease(0, &snapshot)?;
            ensure!(owner.stats.packet_attempts == 0);
            Ok(())
        })
        .await?;
    Ok(())
}
