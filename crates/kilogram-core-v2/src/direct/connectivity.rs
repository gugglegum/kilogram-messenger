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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    CheckMapping,
    Down,
    Up,
    Replaced,
    Moved,
    Gateway,
    Profile,
}

pub(super) struct Monitor {
    pub initial: bool,
    changes: mpsc::Receiver<Change>,
    task: Option<JoinHandle<()>>,
    #[cfg(all(test, feature = "direct-tests"))]
    pub(super) retiring: Option<tokio::sync::oneshot::Sender<()>>,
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
                        Some(if online { Change::Up } else { Change::Down })
                    }
                    // A failed read cannot invalidate a live route or leave
                    // a previously suspended transport permanently parked.
                    (Some(old), None) if !old.online() => {
                        last = None;
                        Some(Change::Up)
                    }
                    (_, None) => None,
                };
                phase(match update {
                    Some(Change::Down) => "network_down",
                    Some(Change::Up) => "network_available",
                    Some(Change::Replaced) => "network_replaced",
                    Some(Change::Moved) => "network_moved",
                    Some(Change::Gateway) => "network_gateway",
                    Some(Change::Profile) => "network_profile",
                    None | Some(Change::CheckMapping) => "network_unchanged",
                });
                // A VPN can keep the primary path intact while the physical
                // LAN carrying a user-selected mapping is replaced.
                if tx
                    .send(update.unwrap_or(Change::CheckMapping))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        Some(Self {
            initial,
            changes,
            task: Some(task),
            #[cfg(all(test, feature = "direct-tests"))]
            retiring: None,
        })
    }

    pub async fn next(slot: &mut Option<Self>) -> Change {
        let Some(monitor) = slot else {
            return std::future::pending().await;
        };
        if let Some(change) = monitor.changes.recv().await {
            return change;
        }
        *slot = None;
        Change::Up
    }

    #[cfg(all(test, feature = "direct-tests"))]
    pub fn simulated() -> (mpsc::Sender<Change>, Self) {
        let (tx, changes) = mpsc::channel(4);
        (
            tx,
            Self {
                initial: true,
                changes,
                task: None,
                retiring: None,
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
