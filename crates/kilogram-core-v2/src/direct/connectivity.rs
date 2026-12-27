//! Wake the Internet owner when Windows replaces the usable network. Iroh
//! still owns path selection. Never infer a peer route from a local adapter.
use super::*;
use std::{collections::BTreeSet, net::IpAddr};
use tokio::{sync::watch, task::JoinHandle};
use windows::Networking::{
    Connectivity::{NetworkInformation, NetworkStatusChangedEventHandler},
    HostNameType,
};

#[derive(PartialEq, Eq)]
struct Snapshot {
    addresses: BTreeSet<IpAddr>,
    // Distinguish two Wi-Fi networks even if DHCP assigned the same IP.
    preferred: Option<u128>,
}

fn snapshot() -> windows::core::Result<Snapshot> {
    let hosts = NetworkInformation::GetHostNames()?;
    let mut addresses = BTreeSet::new();
    for i in 0..hosts.Size()? {
        let host = hosts.GetAt(i)?;
        if !matches!(host.Type()?, HostNameType::Ipv4 | HostNameType::Ipv6) {
            continue;
        }
        let name = host.CanonicalName()?.to_string();
        if let Ok(ip) = name.split('%').next().unwrap_or_default().parse::<IpAddr>()
            && !ip.is_loopback()
            && !ip.is_unspecified()
            && !matches!(ip, IpAddr::V4(a) if a.is_link_local())
            && !matches!(ip, IpAddr::V6(a) if a.is_unicast_link_local())
        {
            addresses.insert(ip);
        }
    }
    // A LAN can work even when Windows has not confirmed Internet access.
    let preferred = NetworkInformation::GetInternetConnectionProfile()
        .and_then(|p| p.NetworkAdapter())
        .and_then(|a| a.NetworkItem())
        .and_then(|n| n.NetworkId())
        .ok()
        .map(|id| id.to_u128());
    Ok(Snapshot {
        addresses,
        preferred,
    })
}

async fn read() -> Option<Snapshot> {
    tokio::task::spawn_blocking(snapshot).await.ok()?.ok()
}

fn online(state: &Option<Snapshot>) -> bool {
    // An unavailable Windows API must never strand a durable outbox.
    state.as_ref().is_none_or(|s| !s.addresses.is_empty())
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
        let initial = online(&last);
        let (tx, changes) = mpsc::channel(4);
        let task = tokio::spawn(async move {
            let _guard = subscription;
            while changed.changed().await.is_ok() {
                // One bounded coalescing window per burst, no idle timer.
                tokio::time::sleep(Duration::from_millis(120)).await;
                changed.borrow_and_update();
                let state = read().await;
                if state != last {
                    last = state;
                    if tx.send(online(&last)).await.is_err() {
                        return;
                    }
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
