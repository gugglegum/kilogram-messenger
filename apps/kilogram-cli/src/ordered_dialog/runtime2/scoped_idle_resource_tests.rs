//! Explicit resource probe only. No timing threshold in the functional suite.
//! A separate observer reads the process counters between these delimiters.
use super::prepared::Pair;
use super::*;

async fn sample(phase: &str) {
    tokio::time::sleep(Duration::from_secs(4)).await;
    eprintln!("KG_IDLE_BEGIN {} {}", std::process::id(), phase);
    tokio::time::sleep(Duration::from_secs(16)).await;
    eprintln!("KG_IDLE_END {} {}", std::process::id(), phase);
}

async fn detached(mut owner: Owner2, enabled: bool) -> Result<()> {
    owner.account_network_requested = enabled;
    let (h, thread) = owner_thread(owner)?;
    sample(if enabled { "no_locator" } else { "offline" }).await;
    let check = h
        .call(move |o| {
            ensure!(o.account_network_requested == enabled);
            for c in o.enabled.clone() {
                ensure!(
                    o.snapshot(c)?.spec.peer_locator.is_none()
                        && o.repository.counts(c)?.sources == 0
                );
            }
            Ok(())
        })
        .await;
    h.stop.store(true, Ordering::Release);
    drop(h);
    thread
        .join()
        .map_err(|_| anyhow::anyhow!("Owner panicked"))?;
    check
}

async fn connected(actors: &Accounts) -> Result<()> {
    let c = db::scoped_context_at(0).context("Primary")?;
    let binding = move |o: &mut Owner2| -> Result<_> {
        if !o.snapshot(c)?.head.active || o.repository.file_feature_id(c)?.is_none() {
            return Ok(None);
        }
        o.require(c, true)?;
        Ok(Some(
            o.leases[context_index(c)]
                .as_ref()
                .context("Lease")?
                .binding,
        ))
    };
    let mut before = Vec::new();
    for h in &actors.handles {
        let bound = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let Some(id) = h.call(binding).await? {
                    return Ok::<_, anyhow::Error>(id);
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await??;
        before.push(bound);
    }
    sample("online_pair").await;
    for (h, id) in actors.handles.iter().zip(before) {
        ensure!(h.call(binding).await? == Some(id), "Connection changed");
    }
    eprintln!("KG_IDLE_BINDINGS stable");
    Ok(())
}

#[test]
fn explicit_idle_resource_probe() -> Result<()> {
    std::thread::Builder::new()
        .name("idle-resource".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let mut pair = Pair::new()?;
                    pair.offline(async |[a, _]| detached(a, false).await)
                        .await?;
                    pair.offline(async |[a, _]| detached(a, true).await).await?;
                    let mut actors = pair.live().await?;
                    let check =
                        tokio::time::timeout(Duration::from_secs(150), connected(&actors)).await;
                    actors.close().await?;
                    check?
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Probe panicked"))?
}
