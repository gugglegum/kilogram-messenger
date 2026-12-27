//! Wake the Internet owner when Windows replaces the usable network. Iroh
//! still owns path selection. Never infer a peer route from a local adapter.
use super::*;
mod adapters;
use adapters::Snapshot;
use tokio::{sync::watch, task::JoinHandle};
use windows::Networking::Connectivity::{NetworkInformation, NetworkStatusChangedEventHandler};

async fn read() -> Option<Snapshot> {
    tokio::task::spawn_blocking(Snapshot::read).await.ok()?
}

struct Subscription(i64);

impl Drop for Subscription {
    fn drop(&mut self) {
        let _ = NetworkInformation::RemoveNetworkStatusChanged(self.0);
    }
}

pub(super) struct Monitor {
    pub initial: bool,
    changes: mpsc::Receiver<bool>,
    task: Option<JoinHandle<()>>,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Monitor {
    pub async fn start(network: Network) -> Option<Self> {
        if !network.uses_relay() {
            return None;
        }
        #[cfg(all(test, feature = "direct-tests"))]
        if network.relay_port.is_some() {
            return None;
        }
        let (wake, mut changed) = watch::channel(());
        let handler = NetworkStatusChangedEventHandler::new(move |_| {
            wake.send_replace(());
            Ok(())
        });
        let subscription = Subscription(NetworkInformation::NetworkStatusChanged(&handler).ok()?);
        let mut last = read().await;
        let initial = last.as_ref().is_none_or(Snapshot::online);
        let (tx, changes) = mpsc::channel(4);
        let task = tokio::spawn(async move {
            let _guard = subscription;
            while changed.changed().await.is_ok() {
                // One bounded coalescing window per burst, no idle timer.
                tokio::time::sleep(Duration::from_millis(120)).await;
                changed.borrow_and_update();
                let update = match (last.as_mut(), read().await) {
                    (Some(old), Some(next)) => old.update(next),
                    (None, Some(next)) => {
                        let online = next.online();
                        last = Some(next);
                        Some(online)
                    }
                    // A failed read cannot invalidate a live route or leave
                    // a previously suspended transport permanently parked.
                    (Some(old), None) if !old.online() => {
                        last = None;
                        Some(true)
                    }
                    (_, None) => None,
                };
                phase(match update {
                    Some(false) => "network_down",
                    Some(true) => "network_available",
                    None => "network_unchanged",
                });
                if let Some(online) = update
                    && tx.send(online).await.is_err()
                {
                    return;
                }
            }
        });
        Some(Self {
            initial,
            changes,
            task: Some(task),
        })
    }

    pub async fn next(slot: &mut Option<Self>) -> bool {
        let Some(monitor) = slot else {
            return std::future::pending().await;
        };
        if let Some(online) = monitor.changes.recv().await {
            return online;
        }
        *slot = None;
        true
    }

    #[cfg(all(test, feature = "direct-tests"))]
    pub fn simulated() -> (mpsc::Sender<bool>, Self) {
        let (tx, changes) = mpsc::channel(4);
        (
            tx,
            Self {
                initial: true,
                changes,
                task: None,
            },
        )
    }
}

#[cfg(all(test, feature = "direct-tests"))]
#[test]
#[ignore = "integration"]
fn direct_windows_network_subscription() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            ensure!(Monitor::start(Network::local()).await.is_none());
            let monitor = Monitor::start(Network::internet())
                .await
                .context("missing Windows subscription")?;
            ensure!(read().await.is_some());
            drop(monitor);
            Ok(())
        })
}
