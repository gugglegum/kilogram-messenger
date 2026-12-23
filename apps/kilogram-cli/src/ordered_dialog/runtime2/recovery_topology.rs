//! Select a DHT topology separately from peer endpoint addresses. Only the
//! controlled qualification process supplies isolated bootstrap addresses.
use anyhow::{Context, Result, ensure};
use kilogram_transport_iroh::{RoutePolicy, ordered2::FreshRoute2, recovery_discovery::Topology};
use std::{
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

const BOOTSTRAP_DEADLINE: Duration = Duration::from_secs(8);

pub(super) async fn topology(route: &FreshRoute2) -> Result<Option<Topology>> {
    if route.lan().is_some() || route.effective()? == RoutePolicy::RelayOnly {
        return Ok(None);
    }
    if let Some(raw) = std::env::var_os("KILOGRAM_RECOVERY_TEST_DHT") {
        #[cfg(debug_assertions)]
        return isolated(&raw, route).map(Some);
        #[cfg(not(debug_assertions))]
        {
            drop(raw);
            anyhow::bail!("Изолированная конфигурация поиска недоступна в этой сборке");
        }
    }
    if !route.is_internet() {
        return Ok(None);
    }
    // Called only for a currently enabled scope. Explicit IPv4 addresses are
    // handed to Mainline, with a second scope check before starting its actor.
    let hosts = kilogram_transport_iroh::recovery_discovery::OFFICIAL_BOOTSTRAP;
    let addresses = tokio::time::timeout(BOOTSTRAP_DEADLINE, async {
        let mut endpoints = Vec::new();
        for host in hosts {
            let Ok(results) = tokio::net::lookup_host(host).await else {
                continue;
            };
            endpoints.extend(
                results
                    .filter_map(|item| match item {
                        SocketAddr::V4(address) => Some(address),
                        SocketAddr::V6(_) => None,
                    })
                    .take(4),
            );
        }
        endpoints.sort_unstable();
        endpoints.dedup();
        endpoints
    })
    .await
    .context("Истёк срок поиска узлов")?;
    ensure!(
        (2..=16).contains(&addresses.len()),
        "Нет достаточно доступных узлов поиска"
    );
    Ok(Some(Topology::Public {
        bind: Ipv4Addr::UNSPECIFIED,
        bootstrap: addresses,
    }))
}

#[cfg(debug_assertions)]
pub(super) fn isolated(raw: &std::ffi::OsStr, route: &FreshRoute2) -> Result<Topology> {
    use std::net::SocketAddrV4;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Isolated {
        bind: SocketAddrV4,
        bootstrap: Vec<SocketAddrV4>,
        destinations: Vec<SocketAddrV4>,
    }
    let raw = raw.to_str().context("Тестовая топология недоступна")?;
    ensure!(
        (1..=4096).contains(&raw.len()),
        "Тестовая топология слишком велика"
    );
    ensure!(
        !route.is_internet()
            && route.effective()? == RoutePolicy::DirectOnly
            && route
                .base()
                .bind
                .is_some_and(|bind| bind.ip().is_loopback()),
        "Тестовый поиск требует loopback-профиль"
    );
    let Isolated {
        bind,
        bootstrap,
        destinations,
    } = serde_json::from_str(raw)?;
    ensure!(bind.port() != 0 && bind.ip().is_loopback()
        && !bootstrap.is_empty() && bootstrap.len() <= destinations.len() && (2..=32).contains(&destinations.len())
        && destinations.iter().enumerate().all(|(index, address)|
            address.ip().is_loopback() && address.port() != 0 && !destinations[..index].contains(address))
        && destinations.contains(&bind)
        && bootstrap.iter().enumerate().all(|(index, address)|
            *address != bind && destinations.contains(address) && !bootstrap[..index].contains(address)),
        "Incomplete isolated destination set");
    // Validation including exact membership and bounds runs again in the
    // patched SDK before it opens a single socket. No default DNS fallback.
    Ok(Topology::Isolated {
        bind,
        bootstrap,
        destinations,
    })
}
