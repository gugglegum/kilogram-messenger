//! Verify the interface that owns the configured IPv4, using Windows' prefix.
use super::*;

#[cfg(windows)]
pub(super) fn verify_interface(lan: wire::DirectLan2) -> Result<()> {
    use std::net::Ipv4Addr;
    use windows::Networking::{Connectivity::NetworkInformation, HostNameType};

    let addresses = NetworkInformation::GetHostNames().context("Enumerate local LAN addresses")?;
    let mut prefix = None;
    for i in 0..addresses.Size()? {
        let address = addresses.GetAt(i)?;
        if address.Type()? != HostNameType::Ipv4
            || address
                .CanonicalName()?
                .to_string()
                .parse::<Ipv4Addr>()
                .ok()
                != Some(lan.local())
        {
            continue;
        }
        let info = address
            .IPInformation()
            .context("LAN IPv4 has no interface information")?;
        let _adapter = info
            .NetworkAdapter()
            .context("LAN IPv4 has no assigned adapter")?;
        let length = info
            .PrefixLength()
            .context("LAN interface prefix unavailable")?
            .Value()?;
        ensure!(
            prefix.replace(length).is_none(),
            "LAN IPv4 is assigned ambiguously"
        );
    }
    lan.check_on_link(prefix.context("LAN IPv4 is not assigned to a local interface")?)?;
    Ok(())
}

#[cfg(not(windows))]
pub(super) fn verify_interface(_lan: wire::DirectLan2) -> Result<()> {
    anyhow::bail!("Fresh Direct LAN requires Windows interface verification")
}

/// Subscribe before taking the first snapshot. Changes coalesce because the
/// owner always verifies the current adapter, address and prefix from scratch.
pub(super) struct InterfaceUpdates {
    changes: tokio::sync::watch::Receiver<()>,
    #[cfg(windows)]
    token: i64,
}

impl InterfaceUpdates {
    #[cfg(windows)]
    pub(super) fn subscribe() -> Result<Self> {
        use windows::Networking::Connectivity::{
            NetworkInformation, NetworkStatusChangedEventHandler,
        };
        let (sender, changes) = tokio::sync::watch::channel(());
        let handler = NetworkStatusChangedEventHandler::new(move |_| {
            sender.send_replace(());
            Ok(())
        });
        let token = NetworkInformation::NetworkStatusChanged(&handler)
            .context("Subscribe to LAN interface changes")?;
        Ok(Self { changes, token })
    }

    #[cfg(not(windows))]
    pub(super) fn subscribe() -> Result<Self> {
        anyhow::bail!("Fresh Direct LAN requires Windows interface verification")
    }

    pub(super) async fn changed(watcher: &mut Option<Self>) -> bool {
        match watcher {
            Some(watcher) => watcher.changes.changed().await.is_ok(),
            None => std::future::pending().await,
        }
    }
}

#[cfg(windows)]
impl Drop for InterfaceUpdates {
    fn drop(&mut self) {
        use windows::Networking::Connectivity::NetworkInformation;
        let _ = NetworkInformation::RemoveNetworkStatusChanged(self.token);
    }
}

#[cfg(all(test, windows))]
#[test]
fn manual_lan_subscribes_and_releases_without_binding_a_socket() -> Result<()> {
    let watcher = InterfaceUpdates::subscribe()?;
    ensure!(watcher.changes.has_changed().is_ok());
    drop(watcher);
    Ok(())
}
