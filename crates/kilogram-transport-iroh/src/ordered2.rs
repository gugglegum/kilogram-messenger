//! Production OD2: explicit Minimal transports and real exporter-bound frames.
use crate::RoutePolicy;
use anyhow::{Context, Result, ensure};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, TransportAddr,
    endpoint::{
        Connection, LocalTransportAddr, NetReportConfig, PortmapperConfig, RecvStream, SendStream,
        presets,
    },
};
use kilogram_protocol::ordered_dialog_v2::{
    self as wire, DirectLan2, Id, ParsedFrame2, ParsedRuntimeLocator2,
};
use serde::{Deserialize, Serialize};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteConfig2 {
    pub policy: RoutePolicy,
    pub bind: Option<SocketAddr>,
    pub relay: Option<String>,
}

/// Only fresh runtime2 can opt into a LAN bind. The shared/indexed route
/// continues to deserialize and validate its original closed configuration.
#[derive(Clone, Debug)]
pub struct FreshRoute2 {
    base: RouteConfig2,
    lan: Option<DirectLan2>,
    internet: bool,
    isolated_loopback: bool,
}
impl From<RouteConfig2> for FreshRoute2 {
    fn from(base: RouteConfig2) -> Self {
        Self {
            base,
            lan: None,
            internet: false,
            isolated_loopback: false,
        }
    }
}
impl FreshRoute2 {
    pub fn isolated_loopback(bind: SocketAddr) -> Result<Self> {
        ensure!(matches!(bind, SocketAddr::V4(addr) if addr.ip().is_loopback()),
            "The isolated account requires a loopback IPv4 bind");
        let mut route = Self::from(RouteConfig2 {
            policy: RoutePolicy::DirectOnly, bind: Some(bind), relay: None,
        });
        route.isolated_loopback = true;
        Ok(route)
    }

    pub fn new(base: RouteConfig2, peer: Option<Ipv4Addr>) -> Result<Self> {
        let Some(peer) = peer else {
            if base.policy == RoutePolicy::Auto
                && base.bind == Some("0.0.0.0:0".parse()?)
                && let Some(relay) = &base.relay
            {
                wire::canonical_runtime_relay(relay)?;
                ensure!(
                    relay.starts_with("https://"),
                    "Internet relay requires HTTPS"
                );
                return Ok(Self {
                    base,
                    lan: None,
                    internet: true,
                    isolated_loopback: false,
                });
            }
            return Ok(base.into());
        };
        let Some(SocketAddr::V4(bind)) = base.bind else {
            anyhow::bail!("LAN requires a concrete IPv4 bind");
        };
        ensure!(
            base.policy == RoutePolicy::DirectOnly && base.relay.is_none() && bind.port() == 0,
            "LAN requires direct-only, an OS-assigned port and no relay"
        );
        Ok(Self {
            base,
            lan: Some(DirectLan2::new(*bind.ip(), peer)?),
            internet: false,
            isolated_loopback: false,
        })
    }
    pub fn base(&self) -> &RouteConfig2 {
        &self.base
    }
    pub fn lan(&self) -> Option<DirectLan2> {
        self.lan
    }
    pub fn is_internet(&self) -> bool { self.internet }
    pub fn effective(&self) -> Result<RoutePolicy> {
        if self.internet {
            Ok(RoutePolicy::Auto)
        } else if self.lan.is_some() {
            Ok(RoutePolicy::DirectOnly)
        } else {
            self.base.effective()
        }
    }
    pub fn remote(&self, locator: &ParsedRuntimeLocator2) -> Result<EndpointAddr> {
        if self.isolated_loopback {
            let fields = locator.fields();
            ensure!(fields.relay.is_none() && !fields.ips.is_empty()
                && fields.ips.iter().all(|address| matches!(address, SocketAddr::V4(addr)
                    if addr.ip().is_loopback() && addr.port() != 0)),
                "The isolated account rejects non-loopback peer addresses");
        }
        let Some(lan) = self.lan else {
            if self.internet {
                let mut base = self.base.clone();
                base.bind = Some("127.0.0.1:0".parse()?);
                return base.remote(locator);
            }
            return self.base.remote(locator);
        };
        let socket = locator.direct_lan_socket(lan.peer())?;
        Ok(
            EndpointAddr::new(EndpointId::from_bytes(&locator.fields().endpoint)?)
                .with_ip_addr(socket),
        )
    }
    pub fn connection_policy(&self, locator: &ParsedRuntimeLocator2) -> Result<RoutePolicy> {
        let Some(lan) = self.lan else {
            if self.internet {
                let mut base = self.base.clone();
                base.bind = Some("127.0.0.1:0".parse()?);
                return base.connection_policy(locator);
            }
            return self.base.connection_policy(locator);
        };
        locator.direct_lan_socket(lan.peer())?;
        Ok(RoutePolicy::DirectOnly)
    }
    pub fn advertisement(&self, endpoint: &Endpoint) -> Result<EndpointAddr> {
        let address = endpoint.addr();
        if let Some(lan) = self.lan {
            let sockets = endpoint.bound_sockets();
            let [bound] = sockets.as_slice() else {
                anyhow::bail!("LAN requires exactly one bound peer UDP socket");
            };
            ensure!(
                bound.ip() == IpAddr::V4(lan.local())
                    && bound.port() != 0
                    && address.ip_addrs().eq(std::iter::once(bound))
                    && address.relay_urls().next().is_none(),
                "LAN bound UDP socket and advertised endpoint disagree"
            );
        }
        Ok(address)
    }
    pub fn selected_lan_peer(
        &self,
        connection: &Connection,
        locator: &ParsedRuntimeLocator2,
    ) -> Result<Option<SocketAddr>> {
        let Some(lan) = self.lan else {
            return Ok(None);
        };
        let socket = locator.direct_lan_socket(lan.peer())?;
        let paths = connection.paths();
        let path = paths
            .iter()
            .find(|path| path.is_selected())
            .context("no selected LAN path")?;
        ensure!(
            path.remote_addr() == &TransportAddr::Ip(socket)
                && matches!(path.local_addr(), LocalTransportAddr::Ip(local)
                    if local.is_none_or(|ip| ip == IpAddr::V4(lan.local()))),
            "selected LAN path differs from signed socket or bound interface"
        );
        Ok(Some(socket))
    }
    pub fn check_lan_path(
        &self,
        connection: &Connection,
        own: &ParsedRuntimeLocator2,
        peer: &ParsedRuntimeLocator2,
        endpoint: Option<&Endpoint>,
    ) -> Result<Option<SocketAddr>> {
        let Some(lan) = self.lan else {
            return Ok(None);
        };
        let selected = self.selected_lan_peer(connection, peer)?;
        let actual =
            self.advertisement(endpoint.context("LAN interface not currently verified")?)?;
        let own_socket = own.direct_lan_socket(lan.local())?;
        ensure!(
            actual.id.as_bytes() == &own.fields().endpoint
                && actual.ip_addrs().eq(std::iter::once(&own_socket))
                && connection.remote_id().as_bytes() == &peer.fields().endpoint,
            "LAN endpoint or local socket no longer matches signed locators"
        );
        Ok(selected)
    }
}
impl RouteConfig2 {
    pub fn effective(&self) -> Result<RoutePolicy> {
        if let Some(url) = &self.relay {
            wire::canonical_runtime_relay(url)?;
        }
        if self.policy != RoutePolicy::RelayOnly {
            let bind = self.bind.context("explicit IP bind required")?;
            ensure!(
                bind.ip().is_loopback(),
                "S4 IP transports require an explicit loopback bind"
            );
            if let SocketAddr::V6(addr) = bind {
                ensure!(
                    addr.scope_id() == 0 && addr.flowinfo() == 0,
                    "unsupported scoped locator address"
                );
            }
        }
        match (self.policy, self.relay.is_some()) {
            (RoutePolicy::DirectOnly, true) => {
                anyhow::bail!("DirectOnly forbids relay configuration")
            }
            (RoutePolicy::RelayOnly, false) => {
                anyhow::bail!("RelayOnly requires an explicit relay")
            }
            (RoutePolicy::RelayOnly, true) => {
                ensure!(self.bind.is_none(), "RelayOnly forbids IP bind");
                Ok(RoutePolicy::RelayOnly)
            }
            (RoutePolicy::Auto, false) => Ok(RoutePolicy::DirectOnly),
            (policy, _) => Ok(policy),
        }
    }
    pub fn remote(&self, locator: &ParsedRuntimeLocator2) -> Result<EndpointAddr> {
        let policy = self.connection_policy(locator)?;
        let f = locator.fields();
        ensure!(
            policy != RoutePolicy::RelayOnly || f.relay.is_some(),
            "relay locator required"
        );
        ensure!(
            policy != RoutePolicy::DirectOnly || !f.ips.is_empty(),
            "direct locator required"
        );
        let mut addr = EndpointAddr::new(EndpointId::from_bytes(&f.endpoint)?);
        if policy != RoutePolicy::RelayOnly {
            for ip in &f.ips {
                addr = addr.with_ip_addr(*ip);
            }
        }
        if policy != RoutePolicy::DirectOnly
            && let Some(relay) = &f.relay
        {
            addr = addr.with_relay_url(relay.parse::<RelayUrl>()?);
        }
        Ok(addr)
    }
    pub fn connection_policy(&self, locator: &ParsedRuntimeLocator2) -> Result<RoutePolicy> {
        let policy = self.effective()?;
        let f = locator.fields();
        if policy == RoutePolicy::DirectOnly {
            ensure!(!f.ips.is_empty(), "direct locator required");
            return Ok(policy);
        }
        match &f.relay {
            Some(url) => {
                ensure!(Some(url) == self.relay.as_ref(), "RelayNotPermitted");
                Ok(policy)
            }
            None => {
                ensure!(
                    policy != RoutePolicy::RelayOnly && !f.ips.is_empty(),
                    "required peer relay missing"
                );
                Ok(RoutePolicy::DirectOnly)
            }
        }
    }
}
pub async fn bind(config: &RouteConfig2) -> Result<Endpoint> {
    bind_alpns(config, config.effective()?, false, false, false, false, false, false).await
}
/// Existing dialogs use negotiated ALPN to select their closed wire decoder.
/// The fresh S4 entry point keeps its original single-ALPN behavior.
pub async fn bind_existing(config: &RouteConfig2) -> Result<Endpoint> {
    bind_alpns(config, config.effective()?, true, false, false, false, false, false).await
}
pub async fn bind_fresh(config: &FreshRoute2) -> Result<Endpoint> {
    bind_fresh_with_files(config, false).await
}
pub async fn bind_fresh_with_files(config: &FreshRoute2, files: bool) -> Result<Endpoint> {
    bind_fresh_with_group_files(config, files, false).await
}

pub async fn bind_fresh_with_group_files(config: &FreshRoute2, files: bool, group_files: bool) -> Result<Endpoint> {
    bind_account(config, files, group_files, false).await
}

pub async fn bind_account(config: &FreshRoute2, files: bool, group_files: bool, channels: bool) -> Result<Endpoint> {
    bind_account_revisions(config, files, group_files, channels, false).await
}

pub async fn bind_account_revisions(config: &FreshRoute2, files: bool, group_files: bool, channels: bool, revisions: bool) -> Result<Endpoint> {
    ensure!(!group_files || files, "Group files require the shared file lane");
    ensure!(!revisions || channels, "Revisions require the channel-capable profile");
    if config.internet {
        let endpoint = Endpoint::builder(presets::N0)
            .clear_address_lookup()
            .clear_ip_transports()
            .transport_config(
                iroh::endpoint::QuicTransportConfig::builder()
                    .max_concurrent_bidi_streams(4_u32.into())
                    .max_concurrent_uni_streams(0_u32.into())
                    .receive_window((4_u32 * 1024 * 1024).into())
                    .build(),
            )
            .bind_addr(config.base.bind.context("Internet bind")?)?
            .relay_mode(RelayMode::custom([config
                .base
                .relay
                .as_ref()
                .context("Internet relay")?
                .parse::<RelayUrl>()?]))
            .alpns(alpns(false, files, group_files, channels, revisions))
            .bind()
            .await?;
        // Direct IP remains usable while a relay is unavailable. Iroh keeps
        // registering/reconnecting its explicit relay in the background.
        return Ok(endpoint);
    }
    let endpoint = bind_alpns(
        config.base(),
        config.effective()?,
        false,
        config.lan().is_some() || config.isolated_loopback,
        files,
        group_files,
        channels,
        revisions,
    )
    .await?;
    if let Err(error) = config.advertisement(&endpoint) {
        endpoint.close().await;
        return Err(error);
    }
    Ok(endpoint)
}
// Current endpoints require the wake lane and the phased room turn.
// Indexed-dialog migration and recovery have their own protocols.
// Both sides can initiate a bounded Deliver RPC after admission. Older
// event routers allowed data streams from the dialing side only.
const EVENTS: &[u8] = b"kg-events/3/";

pub fn event_alpn(protocol: &[u8]) -> Vec<u8> {
    [EVENTS, protocol].concat()
}

pub fn base_alpn(protocol: &[u8]) -> &[u8] {
    protocol.strip_prefix(EVENTS).unwrap_or(protocol)
}

pub fn event_link(connection: &Connection) -> bool {
    connection.alpn().starts_with(EVENTS)
}

fn event_protocols(protocols: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    protocols.into_iter().map(|p| event_alpn(&p)).collect()
}

fn alpns(existing: bool, files: bool, group_files: bool, channels: bool, revisions: bool) -> Vec<Vec<u8>> {
    let list = base_protocols(existing, files, group_files, channels, revisions);
    // The separate indexed-dialog migration harness owns its OD1/OD2
    // decoders. Current account and fresh endpoints accept event links only.
    if existing { list } else { event_protocols(list) }
}

fn base_protocols(existing: bool, files: bool, group_files: bool, channels: bool, revisions: bool) -> Vec<Vec<u8>> {
    let mut list = vec![wire::ALPN.to_vec()];
    if existing { list.push(kilogram_protocol::ordered_dialog_v1::ALPN.to_vec()); }
    if files {
        list.push(kilogram_protocol::attachments_v1::ALPN.to_vec());
        list.push(kilogram_protocol::groups_v1::ALPN.to_vec());
    }
    if group_files {
        list.insert(0, kilogram_protocol::group_files_v1::ALPN.to_vec());
    }
    if channels {
        list.insert(0, kilogram_protocol::channels_v1::ALPN.to_vec());
    }
    if revisions {
        list.insert(0, kilogram_protocol::revisions_v1::ALPN.to_vec());
    }
    list
}

pub fn enable_scoped_identity(endpoint: &Endpoint, files: bool, group_files: bool, channels: bool,
    revisions: bool, replies: bool, reactions: bool) {
    let protocols = scoped_identity_protocols(files, group_files, channels, revisions, replies, reactions);
    endpoint.set_alpns(protocols);
}

pub fn enable_account_recovery(
    endpoint: &Endpoint,
    files: bool,
    group_files: bool,
    channels: bool,
    revisions: bool,
    replies: bool,
    reactions: bool,
    enabled: bool,
) {
    let mut protocols = scoped_identity_protocols(files, group_files, channels, revisions, replies, reactions);
    if enabled {
        protocols.push(kilogram_protocol::recovery_direct_v1::ALPN.to_vec());
    }
    endpoint.set_alpns(protocols);
}

fn scoped_identity_protocols(files: bool, group_files: bool, channels: bool,
    revisions: bool, replies: bool, reactions: bool) -> Vec<Vec<u8>> {
    let mut protocols = base_protocols(false, files, group_files, channels, revisions);
    protocols.insert(0, wire::SCOPED_DIRECT_ALPN.to_vec());
    if replies {
        protocols.insert(0, kilogram_protocol::replies_v1::ALPN.to_vec());
        protocols.insert(0, kilogram_protocol::replies_v1::SCOPED_ALPN.to_vec());
    }
    if reactions {
        protocols.insert(0, kilogram_protocol::reactions_v1::ALPN.to_vec());
        protocols.insert(0, kilogram_protocol::reactions_v1::SCOPED_ALPN.to_vec());
    }
    event_protocols(protocols)
}
async fn bind_alpns(
    config: &RouteConfig2,
    policy: RoutePolicy,
    existing: bool,
    lan: bool,
    files: bool,
    group_files: bool,
    channels: bool,
    revisions: bool,
) -> Result<Endpoint> {
    let mut builder = Endpoint::builder(presets::Minimal)
        .clear_address_lookup()
        .clear_ip_transports()
        .clear_relay_transports()
        .transport_config(
            iroh::endpoint::QuicTransportConfig::builder()
                .max_concurrent_bidi_streams(4_u32.into())
                .max_concurrent_uni_streams(0_u32.into())
                .receive_window((4_u32 * 1024 * 1024).into())
                .build(),
        )
        .alpns(alpns(existing, files, group_files, channels, revisions));
    if lan {
        builder = builder
            .portmapper_config(PortmapperConfig::Disabled)
            .net_report_config(NetReportConfig::minimal());
    }
    if policy != RoutePolicy::RelayOnly {
        builder = builder.bind_addr(config.bind.context("explicit IP bind")?)?;
    }
    if let Some(url) = &config.relay {
        builder = builder.relay_mode(RelayMode::custom([url.parse::<RelayUrl>()?]));
    }
    let endpoint = builder.bind().await?;
    if config.relay.is_some() {
        if let Err(error) = tokio::time::timeout(Duration::from_secs(15), endpoint.online()).await {
            endpoint.close().await;
            return Err(error).context("explicit relay registration timeout");
        }
        let addr = endpoint.addr();
        let urls = addr.relay_urls().collect::<Vec<_>>();
        ensure!(
            urls.len() == 1 && Some(urls[0].as_str()) == config.relay.as_deref(),
            "unexpected relay registration"
        );
    }
    Ok(endpoint)
}

pub fn binding(connection: &Connection, local: Id, dialer: bool) -> Result<Id> {
    let protocol = base_alpn(connection.alpn());
    let groups = protocol == kilogram_protocol::groups_v1::ALPN
        || protocol == kilogram_protocol::group_files_v1::ALPN
        || protocol == kilogram_protocol::channels_v1::ALPN
        || protocol == kilogram_protocol::revisions_v1::ALPN
        || protocol == kilogram_protocol::replies_v1::ALPN
        || protocol == kilogram_protocol::reactions_v1::ALPN;
    let scoped = protocol == wire::SCOPED_DIRECT_ALPN || protocol == kilogram_protocol::replies_v1::SCOPED_ALPN
        || protocol == kilogram_protocol::reactions_v1::SCOPED_ALPN;
    ensure!(protocol == wire::ALPN || protocol == kilogram_protocol::attachments_v1::ALPN || scoped
        || groups, "unsupported OD2 ALPN");
    let remote = *connection.remote_id().as_bytes();
    let (a, b) = if dialer {
        (local, remote)
    } else {
        (remote, local)
    };
    let mut material = [0; 32];
    let mut context = wire::exporter_context(a, b)?;
    if groups || scoped || event_link(connection) {
        context.extend_from_slice(connection.alpn());
    }
    connection
        .export_keying_material(
            &mut material,
            wire::EXPORTER_LABEL,
            &context,
        )
        .map_err(|_| anyhow::anyhow!("OD2 TLS exporter"))?;
    let result = wire::exporter_hash(&material);
    material.fill(0);
    Ok(result)
}
pub async fn write(send: &mut SendStream, frame: &ParsedFrame2) -> Result<()> {
    write_checked(send, frame, || Ok(())).await
}

/// Check the caller's permission again when stream flow control may have yielded.
pub async fn write_checked(
    send: &mut SendStream,
    frame: &ParsedFrame2,
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    ensure!(frame.raw().len() <= wire::MAX_WIRE - 4, "OD2 frame cap");
    check()?;
    send.write_all(&(frame.raw().len() as u32).to_be_bytes())
        .await?;
    check()?;
    send.write_all(frame.raw()).await?;
    check()?;
    send.finish()?;
    Ok(())
}
pub async fn read(receive: &mut RecvStream) -> Result<ParsedFrame2> {
    let mut length = [0; 4];
    receive.read_exact(&mut length).await?;
    let n = u32::from_be_bytes(length) as usize;
    ensure!((1..=wire::MAX_WIRE - 4).contains(&n), "OD2 frame length");
    let mut raw = vec![0; n];
    receive.read_exact(&mut raw).await?;
    let mut trailing = [0; 1];
    ensure!(
        receive.read(&mut trailing).await?.is_none(),
        "OD2 trailing bytes"
    );
    Ok(ParsedFrame2::parse(&raw)?)
}

#[cfg(test)]
mod route_tests {
    use super::*;

    #[test]
    fn usable_peer_internet_is_fresh_explicit_and_preserves_closed_routes() -> Result<()> {
        let base = RouteConfig2 {
            policy: RoutePolicy::Auto,
            bind: Some("0.0.0.0:0".parse()?),
            relay: Some("https://relay.example/".into()),
        };
        ensure!(
            base.effective().is_err(),
            "shared/indexed route was broadened"
        );
        let route = FreshRoute2::new(base.clone(), None)?;
        ensure!(route.internet && route.effective()? == RoutePolicy::Auto && route.lan().is_none());
        for bind in ["0.0.0.0:1", "[::]:0", "192.168.1.2:0"] {
            let changed = RouteConfig2 {
                bind: Some(bind.parse()?),
                ..base.clone()
            };
            ensure!(FreshRoute2::new(changed, None)?.effective().is_err());
        }
        for relay in [None, Some("http://127.0.0.1/".into())] {
            let changed = RouteConfig2 {
                relay,
                ..base.clone()
            };
            ensure!(
                FreshRoute2::new(changed, None)
                    .and_then(|r| r.effective())
                    .is_err()
            );
        }
        ensure!(FreshRoute2::new(base, Some("192.168.1.3".parse()?)).is_err());
        Ok(())
    }

    #[test]
    fn a3_s4_f12_auto_explicit_relay_loopback_bind_table() -> Result<()> {
        let relay = Some("http://127.0.0.1:21002/".to_owned());
        for bind in ["127.0.0.1:0", "[::1]:0"] {
            let auto = RouteConfig2 {
                policy: RoutePolicy::Auto,
                bind: Some(bind.parse()?),
                relay: relay.clone(),
            };
            ensure!(
                auto.effective()? == RoutePolicy::Auto,
                "Auto relay loopback"
            );
            let direct = RouteConfig2 {
                policy: RoutePolicy::DirectOnly,
                relay: None,
                ..auto.clone()
            };
            ensure!(
                direct.effective()? == RoutePolicy::DirectOnly,
                "Direct loopback"
            );
            ensure!(
                RouteConfig2 {
                    relay: None,
                    ..auto.clone()
                }
                .effective()?
                    == RoutePolicy::DirectOnly,
                "Auto None direct"
            );
            ensure!(
                RouteConfig2 {
                    relay: relay.clone(),
                    ..direct
                }
                .effective()
                .is_err(),
                "DirectOnly relay accepted"
            );
            ensure!(
                RouteConfig2 {
                    policy: RoutePolicy::RelayOnly,
                    ..auto
                }
                .effective()
                .is_err(),
                "RelayOnly IP accepted"
            );
        }
        for bind in [
            "0.0.0.0:0",
            "[::]:0",
            "192.168.1.9:0",
            "[2001:db8::1]:0",
            "[fe80::1]:0",
        ] {
            for policy in [RoutePolicy::DirectOnly, RoutePolicy::Auto] {
                for url in [None, relay.clone()] {
                    ensure!(
                        RouteConfig2 {
                            policy,
                            bind: Some(bind.parse()?),
                            relay: url
                        }
                        .effective()
                        .is_err(),
                        "non-loopback accepted before bind: {policy:?}/{bind}"
                    );
                }
            }
        }
        ensure!(
            RouteConfig2 {
                policy: RoutePolicy::RelayOnly,
                bind: None,
                relay: relay.clone()
            }
            .effective()?
                == RoutePolicy::RelayOnly,
            "URL-only RelayOnly"
        );
        for policy in [
            RoutePolicy::DirectOnly,
            RoutePolicy::Auto,
            RoutePolicy::RelayOnly,
        ] {
            ensure!(
                RouteConfig2 {
                    policy,
                    bind: None,
                    relay: None
                }
                .effective()
                .is_err(),
                "empty/empty accepted"
            );
        }
        println!(
            "S4_F12_R1_PASS Auto_explicit_relay_loopback_IPv4_IPv6=true wildcard_LAN_global_linklocal_rejected_before_bind=true prior_route_table_preserved=true"
        );
        Ok(())
    }
}
