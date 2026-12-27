//! Keep a short handover on the same endpoint. During a real outage, stop
//! Iroh's independent relay retries. The profile, queue and identity stay open.
use super::*;

const GRACE: Duration = Duration::from_secs(2);

pub(super) struct Sockets {
    network: Network,
    key: iroh::SecretKey,
    active: Option<Endpoint>,
    transition: JoinSet<Result<Option<Endpoint>>>,
    at: Option<Instant>,
    failures: u32,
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
            },
            bound,
        ))
    }

    pub fn endpoint(&self) -> Option<&Endpoint> {
        self.active.as_ref()
    }

    pub fn changed(&mut self, online: bool) {
        self.failures = 0;
        self.at = (!online && self.active.is_some()).then(|| Instant::now() + GRACE);
    }

    // Only one close or bind at a time, independently of local commands.
    // Every await below is cancel-safe when the owner's select picks another arm.
    pub async fn step(&mut self, online: bool) -> Result<()> {
        if let Some(done) = self.transition.join_next().await {
            match done? {
                Ok(endpoint) => {
                    phase(if endpoint.is_some() {
                        "transport_bound"
                    } else {
                        "transport_closed"
                    });
                    self.active = endpoint;
                    self.changed(online);
                }
                Err(_) if online => {
                    phase("bind_retry");
                    let delay = Duration::from_secs(1 << self.failures.min(4));
                    self.failures = self.failures.saturating_add(1);
                    self.at = Some(Instant::now() + delay);
                }
                Err(_) => self.at = None,
            }
            return Ok(());
        }
        if self.active.is_some() == online {
            return std::future::pending().await;
        }
        if let Some(at) = self.at {
            tokio::time::sleep_until(at.into()).await;
            self.at = None;
        }
        if let Some(ep) = self.active.take() {
            phase("transport_closing");
            self.transition.spawn(async move {
                ep.close().await;
                Ok(None)
            });
        } else {
            phase("transport_binding");
            let network = self.network;
            let key = self.key.clone();
            self.transition.spawn(async move {
                let (ep, _) = transport::bind(key, network, 1).await?;
                Ok(Some(ep))
            });
        }
        Ok(())
    }

    pub async fn close(mut self) -> Result<()> {
        if let Some(done) = self.transition.join_next().await
            && let Ok(Some(ep)) = done?
        {
            ep.close().await;
        }
        if let Some(ep) = self.active {
            ep.close().await;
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
