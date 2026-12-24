//! Two offline profiles. No endpoint, background transport, room or third account.
//! Share only the pre-session setup across checks on the two signed lanes.
use super::*;

#[test]
fn paired_owner_parks_until_signed_locator_and_closes_without_senders() -> Result<()> {
    std::thread::Builder::new()
        .name("paired-owner-idle".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()?
                .block_on(check_pair())
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Paired idle fixture panicked"))?
}

async fn check_pair() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let route = transport::RouteConfig2 {
        policy: kilogram_transport_iroh::RoutePolicy::DirectOnly,
        bind: Some("127.0.0.1:0".parse()?),
        relay: None,
    };
    let mut a = account(&dir.path().join("a"), 11, &route)?;
    let mut b = account(&dir.path().join("b"), 21, &route)?;
    install_pair(&mut a, &mut b, 0, 0, 70)?;
    for side in [&mut a, &mut b] {
        side.owner.route = fixture_loopback_route(&route)?;
        side.owner.recover()?;
        ensure!(side.owner.enabled.len() == 2);
    }
    let first = db::scoped_context_at(0).context("First lane")?;
    let other = db::scoped_context_at(1).context("Second lane")?;
    if a.owner.snapshot(first)?.head.role != 0 {
        std::mem::swap(&mut a, &mut b);
    }
    let address = iroh::EndpointAddr::new(iroh::SecretKey::generate().public())
        .with_ip_addr("127.0.0.1:41000".parse()?);
    let signed = b.owner.rotate_locator(first, [42; 32], &address)?;
    ensure!(manual_dial(&mut b.owner, first)? == ManualDial::WaitForChange);
    let mut owner = a.owner;
    owner.account_network_requested = true;
    let initial = owner.repository.generation();
    let (handle, thread) = owner_thread(owner)?;
    let mut finished = handle.finished.clone();
    let mut idle = handle.idle_probe.subscribe();
    let mut primary = handle.transport_changes[context_index(first)].subscribe();
    let secondary = handle.transport_changes[context_index(other)].subscribe();

    let check = tokio::time::timeout(Duration::from_secs(15), async {
        handle
            .call(move |owner| {
                ensure!(manual_dial(owner, first)? == ManualDial::WaitForChange);
                ensure!(manual_dial(owner, other)? == ManualDial::WaitForChange);
                ensure!(owner.repository.generation() == initial);
                Ok(())
            })
            .await?;
        ensure!(
            idle.recv().await?.is_none(),
            "Unaddressed pair scheduled a retry"
        );
        // Publish between the role check and awaiting the watch. The hint
        // must survive this race, but cannot authorize the other lane.
        let after = handle
            .call(move |owner| {
                ensure!(owner.import_locator(other, signed.clone()).is_err());
                ensure!(owner.repository.generation() == initial);
                owner.import_locator(first, signed)?;
                Ok(owner.repository.generation())
            })
            .await?;
        primary.changed().await?;
        ensure!(!secondary.has_changed()? && after > initial);
        idle = idle.resubscribe();
        handle
            .call(move |owner| {
                ensure!(manual_dial(owner, first)? == ManualDial::Connect);
                ensure!(manual_dial(owner, other)? == ManualDial::WaitForChange);
                ensure!(owner.repository.generation() == after);
                for c in [first, other] {
                    ensure!(owner.snapshot(c)?.head.phase == 0);
                }
                Ok(())
            })
            .await?;
        ensure!(
            idle.recv().await?.is_none(),
            "Idle pair has a polling deadline"
        );
        Ok::<(), anyhow::Error>(())
    })
    .await;
    drop(handle);
    ensure!(
        tokio::time::timeout(Duration::from_secs(5), finished.changed())
            .await?
            .is_err()
    );
    thread
        .join()
        .map_err(|_| anyhow::anyhow!("Paired Owner panicked"))?;
    check??;
    Ok(())
}
