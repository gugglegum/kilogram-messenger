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
}

fn router() -> Option<Router> {
    let nic = netdev::get_default_interface().ok()?;
    if !nic.default
        || !nic.is_up()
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
    Some(Router {
        index: nic.index,
        local,
        gateway: *gateway,
    })
}

async fn current() -> Option<Router> {
    tokio::task::spawn_blocking(router).await.ok().flatten()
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
            && current().await == Some(self.router)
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

async fn acquire(ep: Endpoint, method: PortMethod) -> Attempt<Active> {
    let local_port = port(&ep).ok_or("no_socket")?;
    let outside = observed(&ep).ok_or("no_observation")?;
    let router = current().await.ok_or("no_gateway")?;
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
}
fn status(state: &'static str) -> Event {
    Event::PortMapping { state }
}
impl Manager {
    pub(super) async fn request(
        &mut self,
        method: PortMethod,
        allowed: bool,
        ep: Option<&Endpoint>,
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
        self.request = Some(Box::pin(acquire(ep.clone(), method)));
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
        if current().await != Some(active.router)
            || port(&active.ep) != Some(active.local_port)
            || observed(&active.ep) != Some(*addr.ip())
            || Clock::now() >= active.grant.until
        {
            active.release().await;
            return status("stale");
        }
        self.publish(active).await;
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
        let pending = self.request.take().is_some();
        let Some(active) = self.active.take() else {
            return pending;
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
