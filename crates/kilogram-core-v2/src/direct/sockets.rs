//! Keep a short handover on the same endpoint. During a real outage, stop
//! Iroh's independent relay retries. The profile, queue and identity stay open.
use super::*;

const GRACE: Duration = Duration::from_secs(2);

pub(super) enum Step {
    Progress,
    Retiring,
}

pub(super) struct Sockets {
    network: Network,
    key: iroh::SecretKey,
    active: Option<Endpoint>,
    transition: JoinSet<Result<Option<Endpoint>>>,
    at: Option<Instant>,
    failures: u32,
    retiring: bool,
}

impl Sockets {
    pub async fn open(
        key: iroh::SecretKey,
        network: Network,
        port: u16,
        online: bool,
    ) -> Result<(Self, u16)> {
        let (active, bound) = if network.uses_relay() && !online {
            ensure!(port == 0 || port == 1, "wrong internet profile");
            (None, 1)
        } else {
            let (ep, bound) = transport::bind(key.clone(), network, port).await?;
            (Some(ep), bound)
        };
        Ok((
            Self {
                network,
                key,
                active,
                transition: JoinSet::new(),
                at: None,
                failures: 0,
                retiring: false,
            },
            bound,
        ))
    }

    pub fn endpoint(&self) -> Option<&Endpoint> {
        self.active.as_ref().filter(|_| !self.retiring)
    }

    // Only on a real Down -> different path transition. Keep the two
    // second grace for a quick return to the same network. Also fence
    // an old bind that hasn't finished yet.
    pub fn discard_old_path(&mut self) {
        self.retiring = self.active.is_some() || !self.transition.is_empty();
        if self.retiring {
            phase("discard_previous_path");
        }
    }

    pub fn changed(&mut self, online: bool) {
        self.failures = 0;
        self.at = (!online && self.active.is_some()).then(|| Instant::now() + GRACE);
    }

    // Only one close or bind at a time, independently of local commands.
    // Every await below is cancel-safe when the owner's select picks another arm.
    pub async fn step(&mut self, online: bool) -> Result<Step> {
        if let Some(done) = self.transition.join_next().await {
            match done? {
                Ok(endpoint) => {
                    phase(if endpoint.is_some() {
                        "transport_bound"
                    } else {
                        "transport_closed"
                    });
                    self.retiring &= endpoint.is_some();
                    self.active = endpoint;
                    self.changed(online);
                }
                Err(_) if online => {
                    self.retiring = false;
                    phase("bind_retry");
                    let delay = Duration::from_secs(1 << self.failures.min(4));
                    self.failures = self.failures.saturating_add(1);
                    self.at = Some(Instant::now() + delay);
                }
                Err(_) => {
                    self.retiring = false;
                    self.at = None;
                }
            }
            return Ok(Step::Progress);
        }
        if !self.retiring && self.active.is_some() == online {
            return std::future::pending().await;
        }
        if let Some(at) = self.at {
            tokio::time::sleep_until(at.into()).await;
            self.at = None;
        }
        if let Some(ep) = self.active.take() {
            self.retiring = false;
            phase("transport_closing");
            // GRACE expired or the old path disappeared. Do NOT start and
            // then cancel Endpoint::close: Iroh 1.7.0 sets at_close_start
            // before waiting for QUIC drain, disabling its drop fallback.
            // Instead release the last handle on this lost network. Only
            // the owner can initiate this path, after suspending the queue.
            let released = ep.closed();
            drop(ep);
            self.transition.spawn(async move {
                // In the absence of a close call this can only be signalled
                // by EndpointInner::drop. Never bind a competing identity.
                released.await;
                Ok(None)
            });
            return Ok(Step::Retiring);
        } else {
            phase("transport_binding");
            let network = self.network;
            let key = self.key.clone();
            self.transition.spawn(async move {
                let (ep, _) = transport::bind(key, network, 1).await?;
                Ok(Some(ep))
            });
        }
        Ok(Step::Progress)
    }

    pub async fn close(mut self) -> Result<()> {
        async fn finish(ep: Endpoint) {
            // The profile is already flushed. Allow the usual three
            // initial PTOs, but never cancel the Iroh close future.
            if !ep.close_with_drain_budget(Duration::from_secs(3)).await {
                phase("close_drain_expired");
            }
        }
        if let Some(done) = self.transition.join_next().await
            && let Ok(Some(ep)) = done?
        {
            finish(ep).await;
        }
        if let Some(ep) = self.active {
            finish(ep).await;
        }
        Ok(())
    }
}

pub(super) async fn accept(endpoint: Option<&Endpoint>) -> Option<iroh::endpoint::Incoming> {
    match endpoint {
        Some(ep) => ep.accept().await,
        None => std::future::pending().await,
    }
}

#[cfg(all(test, feature = "direct-tests"))]
#[test]
#[ignore = "integration"]
fn direct_outage_release_before_same_identity_rebind() -> Result<()> {
    use iroh_relay::server::{Server, ServerConfig};
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut config = ServerConfig::default();
            config.relay = Some(super::relay_tests::local_relay_config()?);
            let relay = Server::spawn(config).await?;
            let result = tokio::time::timeout(Duration::from_secs(15), async {
                let mut network = Network::internet();
                let addr = relay.http_addr().context("missing listener")?;
                ensure!(addr.ip().is_loopback());
                network.relay_port = Some(addr.port());
                let key = iroh::SecretKey::from_bytes(&[71; 32]);
                let id = key.public();
                let (mut owner, _) = Sockets::open(key, network, 0, true).await?;
                owner.changed(false);
                owner.changed(true);
                ensure!(owner.endpoint().is_some());
                let held = owner.endpoint().context("initial bind")?.clone();
                held.online().await;
                let gone = held.closed();
                owner.changed(false);
                // Return on a different gateway *before* grace expires,
                // while another job still owns the old, live endpoint.
                owner.changed(true);
                owner.discard_old_path();
                ensure!(owner.endpoint().is_none());
                ensure!(matches!(owner.step(true).await?, Step::Retiring));
                tokio::task::yield_now().await;
                tokio::select! {
                    biased;
                    _ = owner.step(true) => anyhow::bail!("early bind"),
                    _ = std::future::ready(()) => {}
                }
                ensure!(owner.endpoint().is_none() && !held.is_closed());
                drop(held);
                gone.await;
                owner.step(true).await?;
                ensure!(owner.endpoint().is_none());
                owner.step(true).await?;
                owner.step(true).await?;
                let ep = owner.endpoint().context("missing replacement")?;
                ensure!(ep.id() == id);
                ep.online().await;
                let observer = ep.clone();
                owner.close().await?;
                ensure!(observer.is_closed());
                observer.closed().await;
                Ok::<_, anyhow::Error>(())
            })
            .await;
            relay.shutdown().await?;
            result.context("Iroh rebind timed out")?
        })
}
