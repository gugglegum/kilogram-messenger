//! IPv4 fallback for an explicitly enabled Internet profile. Binding responses
//! are unauthenticated hints, never evidence of a path or a peer's identity.
use std::net::{IpAddr, SocketAddrV4 as Addr};

use super::{DnsResolver, Duration, Metrics};
use crate::socket::transports::ip::renewal::Binding;

const COOKIE: [u8; 4] = 0x2112_a442u32.to_be_bytes();
type Tx = [u8; 12];

/// Fields understood by the IPv4 Binding parser.
#[derive(Debug, Default, Clone, Copy)]
#[cfg_attr(not(feature = "unstable-net-report"), allow(unreachable_pub))]
pub struct Reply {
    /// Source mapping observed by the server.
    pub mapped: Option<Addr>,
    /// Alternate address for the opt-in filtering diagnostic only.
    pub other: Option<Addr>,
    origin: Option<Addr>,
}

fn public(a: Addr) -> bool {
    let ip = a.ip();
    let [x, y, z, _] = ip.octets();
    a.port() >= 1024
        && x > 0
        && x < 224
        && !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_documentation()
        && !(x == 100 && (64..=127).contains(&y))
        && !(x == 198 && (18..=19).contains(&y))
        && !(x == 192 && ((y == 0 && z == 0) || (y == 88 && z == 99)))
}

fn address(value: &[u8], xor: bool) -> Option<Addr> {
    let [0, 1, hi, lo, a, b, c, d] = <[u8; 8]>::try_from(value).ok()? else {
        return None;
    };
    let mut ip = [a, b, c, d];
    let mut port = u16::from_be_bytes([hi, lo]);
    if xor {
        for (byte, mask) in ip.iter_mut().zip(COOKIE) {
            *byte ^= mask;
        }
        port ^= u16::from_be_bytes([COOKIE[0], COOKIE[1]]);
    }
    (port != 0).then(|| Addr::new(ip.into(), port))
}

#[cfg_attr(not(feature = "unstable-net-report"), allow(unreachable_pub))]
impl Reply {
    /// Read a matched Binding success. Also used for the diagnostic change-request experiment.
    pub fn decode(data: &[u8], tx: Tx, src: Addr) -> Option<Reply> {
        let head = data.get(..20)?;
        let len = usize::from(u16::from_be_bytes([head[2], head[3]]));
        if head[..2] != [1, 1]
            || !len.is_multiple_of(4)
            || len + 20 != data.len()
            || head[4..8] != COOKIE
            || head[8..] != tx
        {
            return None;
        }
        let mut rest = &data[20..];
        let mut r = Reply::default();
        let mut plain = None;
        while !rest.is_empty() {
            let header = rest.get(..4)?;
            let n = usize::from(u16::from_be_bytes([header[2], header[3]]));
            let v = rest.get(4..4 + n)?;
            rest = rest.get(4 + n.next_multiple_of(4)..)?;
            match u16::from_be_bytes([header[0], header[1]]) {
                0x0020 if r.mapped.is_none() => r.mapped = Some(address(v, true)?),
                0x0001 if plain.is_none() => plain = Some(address(v, false)?),
                0x802b if r.origin.is_none() => r.origin = Some(address(v, false)?),
                0x802c if r.other.is_none() => r.other = Some(address(v, false)?),
                0x0020 | 0x0001 | 0x802b | 0x802c => return None,
                typ if typ < 0x8000 => return None,
                _ => {}
            }
        }
        if r.origin.is_some_and(|o| o != src)
            || matches!((r.mapped,plain),(Some(a),Some(b)) if a!=b)
        {
            return None;
        }
        let mapped = r.mapped.or(plain)?;
        if !public(mapped) {
            return None;
        }
        r.mapped = Some(mapped);
        Some(r)
    }

    /// Require identical public endpoints from two independently addressed
    /// services. Never follow alternate or redirected destinations.
    pub fn consensus(a: (Addr, Self), b: (Addr, Self)) -> Option<Addr> {
        let mapped = a.1.mapped?;
        (public(a.0)
            && public(b.0)
            && a.0.ip().octets()[..3] != b.0.ip().octets()[..3]
            && public(mapped)
            && mapped == b.1.mapped?)
            .then_some(mapped)
    }
}

async fn ask(
    resolver: &DnsResolver,
    binding: &Binding,
    host: &'static str,
    metrics: &Metrics,
) -> Option<(Addr, Reply)> {
    let dst = resolver
        .lookup_ipv4(host, Duration::from_millis(650))
        .await
        .ok()?
        .find_map(|ip| match ip {
            IpAddr::V4(ip) => Some(Addr::new(ip, 3478)).filter(|addr| public(*addr)),
            _ => None,
        })?;
    let nonce: Tx = rand::random();
    let packet = binding.stun(dst, nonce, metrics).await?;
    let reply = Reply::decode(&packet, nonce, dst)?;
    metrics.stun4_replies.inc();
    Some((dst, reply))
}

pub(super) async fn discover(
    resolver: &DnsResolver,
    binding: &Binding,
    epoch: u64,
    metrics: &Metrics,
) -> Option<Addr> {
    if binding.epoch() != epoch {
        return None;
    }
    metrics.stun4_checks.inc();
    let (a, b) = tokio::join!(
        ask(resolver, binding, "stun.cloudflare.com", metrics),
        ask(resolver, binding, "global.stun.twilio.com", metrics)
    );
    if binding.epoch() != epoch {
        return None;
    }
    let result = Reply::consensus(a?, b?);
    if result.is_none() {
        metrics.stun4_conflicts.inc();
    }
    result
}
