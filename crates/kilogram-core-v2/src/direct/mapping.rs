//! An explicitly requested, one-shot mapping for the already bound QUIC port.
//! No saved authority, mapping at startup, periodic discovery, or fallback
//! to another router/protocol. All network futures live in the owner select.
use super::*;
use iroh::Watcher;
use netdev::interface::types::InterfaceType;
use std::{
    future::{Future, pending},
    net::{IpAddr, SocketAddr, SocketAddrV4},
    pin::Pin,
};
use tokio::time::{Instant as Clock, timeout};
mod protocol;
use protocol::Grant;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PortMethod {
    Off,
    Pcp,
    NatPmp,
    Upnp,
}

const SECONDS: u32 = 300;
// Optional two-device field check. A throwaway key is supplied out of
// band to both debug launchers. Never record the key, address or port.
pub(super) fn trace_path(label: &'static str, addr: SocketAddr) {
    if !cfg!(debug_assertions) {
        return;
    }
    let SocketAddr::V4(addr) = addr else {
        return;
    };
    if !public(*addr.ip()) {
        return;
    }
    let Ok(value) = std::env::var("KILOGRAM_TRACE_MAPPING") else {
        return;
    };
    let Ok(key) = parse::<32>(&value) else {
        return;
    };
    let digest = blake3::keyed_hash(&key, addr.to_string().as_bytes());
    let mut tag = String::from(label);
    for &byte in &digest.as_bytes()[..12] {
        tag.push(char::from(b'a' + (byte >> 4)));
        tag.push(char::from(b'a' + (byte & 15)));
    }
    phase(&tag);
}
type Refusal = &'static str;
type Attempt<T> = std::result::Result<T, Refusal>;

pub(super) fn public(ip: Ipv4Addr) -> bool {
    let [x, y, z, _] = ip.octets();
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_documentation()
        && x > 0
        && x < 224
        && !(x == 100 && (64..=127).contains(&y))
        && !(x == 198 && (18..=19).contains(&y))
        && !(x == 192 && y == 0 && z == 0)
        && !(x == 192 && y == 88 && z == 99)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Router {
    index: u32,
    local: Ipv4Addr,
    gateway: Ipv4Addr,
    primary: bool,
    fingerprint: blake3::Hash,
}

#[derive(Serialize)]
pub struct PortAdapter {
    token: String,
    name: String,
    primary: bool,
}

fn candidate(nic: netdev::Interface, default: Option<u32>) -> Option<(Router, String)> {
    if !nic.is_up()
        || !nic.is_physical()
        || nic.is_tun()
        || !matches!(
            nic.if_type,
            InterfaceType::Ethernet | InterfaceType::Wireless80211
        )
    {
        return None;
    }
    let g = nic.gateway?;
    let [gateway] = g.ipv4.as_slice() else {
        return None;
    };
    let mut matching = nic.ipv4.iter().filter(|n| n.contains(gateway));
    let lan = matching.next()?;
    let local = lan.addr();
    if matching.next().is_some()
        || !local.is_private()
        || !gateway.is_private()
        || *gateway == local
        || [lan.network(), lan.broadcast()].contains(gateway)
    {
        return None;
    }
    let name = nic
        .friendly_name
        .as_deref()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(48)
        .collect::<String>();
    let label = format!("{} · #{}", name.trim(), nic.index);
    // Keep adapter identity and gateway link-layer hints local, including
    // when a replacement Wi-Fi LAN uses exactly the same private subnet.
    let fingerprint = blake3::hash(
        format!(
            "{:?}:{:?}:{:?}:{default:?}",
            nic.name, nic.mac_addr, g.mac_addr
        )
        .as_bytes(),
    );
    Some((
        Router {
            index: nic.index,
            local,
            gateway: *gateway,
            primary: default == Some(nic.index),
            fingerprint,
        },
        label,
    ))
}

async fn inventory() -> Vec<(Router, String)> {
    tokio::task::spawn_blocking(|| {
        let all = netdev::get_interfaces();
        let mut defaults = all.iter().filter(|n| n.default);
        let default = defaults
            .next()
            .map(|n| n.index)
            .filter(|_| defaults.next().is_none());
        let mut routers = all
            .into_iter()
            .filter_map(|n| candidate(n, default))
            .collect::<Vec<_>>();
        routers.sort_by_key(|(r, _)| (!r.primary, r.index));
        routers
    })
    .await
    .unwrap_or_default()
}

async fn current(target: Router) -> bool {
    inventory().await.iter().any(|(r, _)| *r == target)
}

// Use the chat socket and its normal routing policy. Never force a public
// probe onto the selected LAN, which could bypass the user's VPN.
async fn fresh_ip(ep: &Endpoint, host: &'static str) -> Option<Ipv4Addr> {
    Some(*binding(ep, host).await?.1.mapped?.ip())
}

pub(super) async fn binding(
    ep: &Endpoint,
    host: &'static str,
) -> Option<(SocketAddrV4, iroh::endpoint::StunReply)> {
    let dst = tokio::net::lookup_host((host, 3478))
        .await
        .ok()?
        .find_map(|s| match s {
            SocketAddr::V4(v) if public(*v.ip()) => Some(v),
            _ => None,
        })?;
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).ok()?;
    let data = ep.diagnostic_stun(dst, nonce).await?;
    Some((dst, iroh::endpoint::StunReply::decode(&data, nonce, dst)?))
}

fn verify_exit(outside: Ipv4Addr, answers: [Option<Ipv4Addr>; 2]) -> Attempt<()> {
    if answers.iter().all(Option::is_none) {
        return Err("no_observation");
    }
    if answers.into_iter().flatten().any(|a| a != outside) {
        return Err("different_wan");
    }
    Ok(())
}

fn port(ep: &Endpoint) -> Option<u16> {
    let sockets = ep.bound_sockets();
    let mut v4 = sockets.iter().filter(|s| s.is_ipv4());
    let bound = v4.next()?;
    (v4.next().is_none() && bound.ip().is_unspecified() && bound.port() >= 1024 && !ep.is_closed())
        .then_some(bound.port())
}

// Only accept a public IP independently seen by this endpoint before the
// request. The gateway is never an address oracle for a different host.
fn observed(ep: &Endpoint) -> Option<Ipv4Addr> {
    let mut seen = None;
    for addr in ep.addr().ip_addrs() {
        if let IpAddr::V4(ip) = addr.ip()
            && public(ip)
        {
            if seen.is_some_and(|prev| prev != ip) {
                return None;
            }
            seen = Some(ip);
        }
    }
    seen
}

pub(super) struct Active {
    ep: Endpoint,
    router: Router,
    local_port: u16,
    grant: Grant,
}
impl Active {
    async fn release(&self) {
        // Never send a deletion to a replacement home router. A timed-out
        // request can still leave a remote rule until its lease expires.
        if Clock::now() < self.grant.until
            && current(self.router).await
            && Clock::now() < self.grant.until
        {
            self.grant.release().await;
        }
    }
    async fn watch(&self) -> Refusal {
        let mut addr = self.ep.watch_addr();
        loop {
            if self.ep.is_closed()
                || !self
                    .ep
                    .bound_sockets()
                    .iter()
                    .any(|s| s.is_ipv4() && s.port() == self.local_port)
            {
                return "rebound";
            }
            if self.ep.addr().ip_addrs().any(|a| {
                matches!(a.ip(),
                IpAddr::V4(ip) if public(ip) && ip!=*self.grant.external.ip())
            }) {
                return "wan_changed";
            }
            tokio::select! {
                _=tokio::time::sleep_until(self.grant.until)=>return "expired",
                r=addr.updated()=>if r.is_err(){return "rebound";},
            }
        }
    }
}

async fn acquire(ep: Endpoint, method: PortMethod, selected: Option<Router>) -> Attempt<Active> {
    let local_port = port(&ep).ok_or("no_socket")?;
    let outside = observed(&ep).ok_or("no_observation")?;
    let router = match selected {
        None => {
            inventory()
                .await
                .into_iter()
                .find(|(r, _)| r.primary)
                .ok_or("no_gateway")?
                .0
        }
        Some(router) => router,
    };
    if !router.primary {
        let (a, b) = timeout(Duration::from_secs(3), async {
            tokio::join!(
                fresh_ip(&ep, "stun.cloudflare.com"),
                fresh_ip(&ep, "global.stun.twilio.com")
            )
        })
        .await
        .map_err(|_| "no_observation")?;
        verify_exit(outside, [a, b])?;
    }
    if !current(router).await || port(&ep) != Some(local_port) || observed(&ep) != Some(outside) {
        return Err("stale");
    }
    let local = SocketAddrV4::new(router.local, local_port);
    let grant = timeout(
        Duration::from_secs(5),
        protocol::obtain(method, local, router.gateway, outside),
    )
    .await
    .map_err(|_| "timeout")??;
    Ok(Active {
        ep,
        router,
        local_port,
        grant,
    })
}

type Pending = Pin<Box<dyn Future<Output = Attempt<Active>> + Send>>;

#[derive(Default)]
pub(super) struct Manager {
    request: Option<Pending>,
    active: Option<Active>,
    choices: BTreeMap<String, (Router, Clock)>,
}
pub(super) fn status(state: &'static str) -> Event {
    phase(match state {
        "active" => "mapping_active",
        "pending" => "mapping_pending",
        "off" => "mapping_off",
        "expired" => "mapping_expired",
        "network_changed" => "mapping_network_changed",
        "no_observation" => "mapping_no_observation",
        "different_wan" => "mapping_different_wan",
        _ => "mapping_unavailable",
    });
    Event::PortMapping { state }
}
impl Manager {
    pub(super) async fn adapters(&mut self, allowed: bool) -> Event {
        if self.request.is_some() || self.active.is_some() {
            return status("busy");
        }
        self.choices.clear();
        if !allowed {
            return status("disabled");
        }
        let mut adapters = Vec::new();
        for (router, name) in inventory().await.into_iter().take(16) {
            let mut id = [0; 16];
            if getrandom::fill(&mut id).is_err() {
                return status("random");
            }
            let token = encode(&id);
            self.choices.insert(
                token.clone(),
                (router, Clock::now() + Duration::from_secs(120)),
            );
            adapters.push(PortAdapter {
                token,
                name,
                primary: router.primary,
            });
        }
        Event::PortAdapters { adapters }
    }
    pub(super) async fn revalidate(&mut self) -> Option<Event> {
        if let Some(active) = &self.active
            && !current(active.router).await
        {
            self.cancel(false).await;
            return Some(status("network_changed"));
        }
        None
    }
    pub(super) async fn request_on(
        &mut self,
        method: PortMethod,
        allowed: bool,
        ep: Option<&Endpoint>,
        adapter: Option<String>,
    ) -> Event {
        if method == PortMethod::Off {
            self.cancel(true).await;
            return status("off");
        }
        let Some(ep) = ep.filter(|_| allowed) else {
            return status("disabled");
        };
        if self.request.is_some() || self.active.is_some() {
            return status("busy");
        }
        let choices = std::mem::take(&mut self.choices);
        let selected = if let Some(token) = adapter {
            let Some(&(router, until)) = choices.get(&token) else {
                return status("stale");
            };
            if Clock::now() >= until {
                return status("stale");
            }
            Some(router)
        } else {
            None
        };
        self.request = Some(Box::pin(acquire(ep.clone(), method, selected)));
        status("pending")
    }

    pub(super) async fn next(&mut self) -> Attempt<Active> {
        if let Some(request) = &mut self.request {
            return request.await;
        }
        if let Some(active) = &self.active {
            return Err(active.watch().await);
        }
        pending().await
    }

    pub(super) async fn apply(&mut self, update: Attempt<Active>) -> Event {
        self.request = None;
        let active = match update {
            Err(reason) => {
                self.cancel(reason == "rebound").await;
                return status(reason);
            }
            Ok(active) => active,
        };
        let addr = active.grant.external;
        if !current(active.router).await
            || port(&active.ep) != Some(active.local_port)
            || observed(&active.ep) != Some(*addr.ip())
            || Clock::now() >= active.grant.until
        {
            active.release().await;
            return status("stale");
        }
        phase(if addr.port() == active.local_port {
            "mapping_same_port"
        } else {
            "mapping_new_port"
        });
        self.publish(active).await;
        trace_path("leased_", addr.into());
        status("active")
    }

    async fn publish(&mut self, active: Active) {
        active
            .ep
            .add_external_addr(SocketAddr::V4(active.grant.external))
            .await;
        self.active = Some(active);
    }

    pub(super) async fn cancel(&mut self, release: bool) -> bool {
        let offered = !self.choices.is_empty();
        self.choices.clear();
        let pending = self.request.take().is_some();
        let Some(active) = self.active.take() else {
            return pending || offered;
        };
        active
            .ep
            .remove_external_addr(&SocketAddr::V4(active.grant.external))
            .await;
        if release {
            active.release().await;
        }
        true
    }
}
