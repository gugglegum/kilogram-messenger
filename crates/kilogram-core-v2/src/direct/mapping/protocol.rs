//! Bounded MAP subset of RFC 6887 §11 and RFC 6886 §3. Only a nonzero
//! internal UDP port on the requesting host. No wildcard delete or renew.
use super::*;
use igd_next::{
    PortMappingProtocol::UDP,
    aio::{
        Gateway,
        tokio::{Tokio, search_gateway},
    },
};
use tokio::net::UdpSocket;

pub(super) struct Grant {
    pub(super) external: SocketAddrV4,
    pub(super) until: Clock,
    cleanup: Cleanup,
}
enum Cleanup {
    Datagram(UdpSocket, Vec<u8>),
    Soap(Box<Gateway<Tokio>>),
}
impl Grant {
    pub(super) async fn release(&self) {
        let _ = timeout(Duration::from_millis(650), async {
            match &self.cleanup {
                Cleanup::Datagram(socket, bytes) => {
                    let _ = socket.send(bytes).await;
                }
                Cleanup::Soap(igd) => {
                    let _ = igd.remove_port(UDP, self.external.port()).await;
                }
            }
        })
        .await;
    }

    async fn checked(self, expected: Ipv4Addr) -> Attempt<Self> {
        if self.external.port() < 1024
            || !public(*self.external.ip())
            || *self.external.ip() != expected
            || self.until <= Clock::now()
        {
            if self.until > Clock::now() && self.external.port() != 0 {
                self.release().await;
            }
            return Err("unusable");
        }
        Ok(self)
    }
}

fn pcp_request(local: SocketAddrV4, nonce: [u8; 12]) -> [u8; 60] {
    let mut map = [0; 60];
    map[0..2].copy_from_slice(&[2, 1]);
    map[4..8].copy_from_slice(&SECONDS.to_be_bytes());
    map[8..24].copy_from_slice(&local.ip().to_ipv6_mapped().octets());
    map[24..36].copy_from_slice(&nonce);
    map[36] = 17;
    map[40..42].copy_from_slice(&local.port().to_be_bytes());
    map[44..60].copy_from_slice(&Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().octets());
    map
}

fn pmp_request(local: u16, seconds: u32) -> [u8; 12] {
    let mut map = [0; 12];
    map[1] = 1;
    map[4..6].copy_from_slice(&local.to_be_bytes());
    map[8..12].copy_from_slice(&seconds.to_be_bytes());
    map
}

// Connected socket pins both the gateway and the source port. A malformed,
// delayed or denied reply never selects a different protocol.
async fn exchange<const N: usize>(socket: &UdpSocket, request: &[u8]) -> Attempt<[u8; N]> {
    let mut reply = [0; 1101];
    socket.send(request).await.map_err(|_| "send")?;
    let n = socket.recv(&mut reply).await.map_err(|_| "receive")?;
    if n != N || reply[..4] != [request[0], request[1] | 128, 0, 0] {
        return Err("refused");
    }
    reply[..N].try_into().map_err(|_| "length")
}

fn address(reply: [u8; 12], expected: Ipv4Addr) -> Attempt<()> {
    let ip = Ipv4Addr::new(reply[8], reply[9], reply[10], reply[11]);
    if !public(ip) {
        return Err("nested_nat");
    }
    if ip != expected {
        return Err("different_wan");
    }
    Ok(())
}

async fn datagram(
    method: PortMethod,
    local: SocketAddrV4,
    gateway: SocketAddrV4,
    expected: Ipv4Addr,
) -> Attempt<Grant> {
    if local.port() < 1024 || !public(expected) {
        return Err("unusable");
    }
    let socket = UdpSocket::bind((*local.ip(), 0))
        .await
        .map_err(|_| "bind")?;
    socket.connect(gateway).await.map_err(|_| "gateway")?;
    let started = Clock::now();
    let (external, lifetime, delete) = match method {
        PortMethod::NatPmp => {
            address(exchange(&socket, &[0, 0]).await?, expected)?;
            let res = exchange::<16>(&socket, &pmp_request(local.port(), SECONDS)).await?;
            if res[8..10] != local.port().to_be_bytes() {
                return Err("mismatch");
            }
            let port = u16::from_be_bytes([res[10], res[11]]);
            (
                SocketAddrV4::new(expected, port),
                u32::from_be_bytes(res[12..16].try_into().map_err(|_| "length")?),
                pmp_request(local.port(), 0).to_vec(),
            )
        }
        PortMethod::Pcp => {
            // A gateway that knows NAT-PMP can warn us about double NAT
            // before a MAP. PCP-only devices may ignore the query or return
            // UNSUPP_VERSION. Keep its replies off the MAP socket.
            if let Ok(probe) = UdpSocket::bind((*local.ip(), 0)).await
                && probe.connect(gateway).await.is_ok()
                && let Ok(Ok(reply)) =
                    timeout(Duration::from_millis(350), exchange::<12>(&probe, &[0, 0])).await
            {
                address(reply, expected)?;
            }
            let mut nonce = [0; 12];
            getrandom::fill(&mut nonce).map_err(|_| "random")?;
            let mut map = pcp_request(local, nonce);
            let res = exchange::<60>(&socket, &map).await?;
            if res[24..37] != map[24..37] || res[40..42] != map[40..42] {
                return Err("mismatch");
            }
            let ip =
                std::net::Ipv6Addr::from(<[u8; 16]>::try_from(&res[44..60]).map_err(|_| "length")?);
            let port = u16::from_be_bytes([res[42], res[43]]);
            map[4..8].fill(0);
            map[42..60].copy_from_slice(&res[42..60]);
            (
                SocketAddrV4::new(ip.to_ipv4_mapped().unwrap_or(Ipv4Addr::UNSPECIFIED), port),
                u32::from_be_bytes(res[4..8].try_into().map_err(|_| "length")?),
                map.to_vec(),
            )
        }
        _ => return Err("unsupported"),
    };
    let grant = Grant {
        external,
        until: started + Duration::from_secs(lifetime.min(SECONDS).into()),
        cleanup: Cleanup::Datagram(socket, delete),
    };
    if lifetime > SECONDS {
        grant.release().await;
        return Err("long_lease");
    }
    grant.checked(expected).await
}

async fn upnp(local: SocketAddrV4, discovery: SocketAddrV4, expected: Ipv4Addr) -> Attempt<Grant> {
    let mut options = igd_next::SearchOptions::default();
    options.bind_addr = SocketAddrV4::new(*local.ip(), 0).into();
    options.broadcast_address = discovery.into();
    #[cfg(all(test, feature = "direct-tests"))]
    if discovery.ip().is_loopback() {
        options
            .allowed_gateway_ips
            .push(IpAddr::V4(*discovery.ip()));
    }
    // Unicast SSDP on the selected LAN only. Do not follow a service
    // advertised on some other IP or retry a refusal with a permanent rule.
    let igd = search_gateway(options).await.map_err(|_| "discovery")?;
    if igd.addr.ip() != IpAddr::V4(*discovery.ip()) {
        return Err("different_gateway");
    }
    // igd-next encodes only the arguments announced by the gateway.
    // An incomplete schema must never turn this into a permanent mapping.
    let args = [
        "NewRemoteHost",
        "NewExternalPort",
        "NewProtocol",
        "NewInternalPort",
        "NewInternalClient",
        "NewEnabled",
        "NewPortMappingDescription",
        "NewLeaseDuration",
    ];
    let schema = |name: &str, expected: &[&str]| {
        igd.control_schema.get(name).is_some_and(|a| {
            a.len() == expected.len() && expected.iter().all(|k| a.iter().any(|v| v == k))
        })
    };
    let action = if igd.control_schema.contains_key("AddAnyPortMapping") {
        "AddAnyPortMapping"
    } else {
        "AddPortMapping"
    };
    if !schema(action, &args) || !schema("DeletePortMapping", &args[..3]) {
        return Err("incomplete_schema");
    }
    let ip = igd.get_external_ip().await.map_err(|_| "no_wan")?;
    if ip != IpAddr::V4(expected) || !public(expected) {
        return Err("different_wan");
    }
    let started = Clock::now();
    let port = igd
        .add_any_port(UDP, local.into(), SECONDS, "Kilogram")
        .await
        .map_err(|_| "refused")?;
    Grant {
        external: SocketAddrV4::new(expected, port),
        until: started + Duration::from_secs(SECONDS.into()),
        cleanup: Cleanup::Soap(Box::new(igd)),
    }
    .checked(expected)
    .await
}

#[cfg(all(test, feature = "direct-tests"))]
mod tests;

pub(super) async fn obtain(
    method: PortMethod,
    local: SocketAddrV4,
    gateway: Ipv4Addr,
    expected: Ipv4Addr,
) -> Attempt<Grant> {
    match method {
        PortMethod::Upnp => upnp(local, SocketAddrV4::new(gateway, 1900), expected).await,
        PortMethod::Off => Err("disabled"),
        _ => datagram(method, local, SocketAddrV4::new(gateway, 5351), expected).await,
    }
}
