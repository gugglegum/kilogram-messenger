//! Bounded reader/publisher of Iroh's existing DNS-SD wire format (irohv1/UDP).
//! Unlike the SDK's general LAN directory, this stores only the saved endpoint.
//! An address is never authority: Iroh TLS + the existing capability/artifact
//! checks still authenticate every control exchange. No TXT/user/account data.
use super::*;
use futures_util::{Stream, stream};
use hickory_proto::{
    op::{Message, MessageType, OpCode, Query},
    rr::{DNSClass, Name, RData, Record, RecordType, rdata},
};
use iroh::address_lookup::{AddressLookup, Error as LookupError, Item};
use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    pin::Pin,
    time::Instant,
};
use tokio::{net::UdpSocket, sync::watch, task::JoinHandle};

const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const PORT: u16 = 5353;
const PACKET: usize = 1472;
const ADDRESSES: usize = 8;
const LIFETIME: Duration = Duration::from_secs(15);
const CADENCE: Duration = Duration::from_secs(5);
const SOURCE: &str = "kilogram-iroh-mdns";
fn service() -> Result<Name> {
    Ok(Name::from_ascii("_irohv1._udp.local.")?)
}
fn label(id: EndpointId) -> String {
    data_encoding::BASE32_NOPAD
        .encode(id.as_bytes())
        .to_ascii_lowercase()
}
fn instance(id: EndpointId) -> Result<Name> {
    Ok(Name::from_ascii(format!("{}.{}", label(id), service()?))?)
}
fn target(id: EndpointId, port: u16) -> Result<Name> {
    Ok(Name::from_ascii(format!("{}-{port}.local.", label(id)))?)
}
fn private_v4(address: SocketAddr) -> bool {
    matches!(address,SocketAddr::V4(a) if a.port()!=0 && !a.ip().is_unspecified() && !a.ip().is_multicast()
        && (a.ip().is_private() || a.ip().is_link_local() || a.ip().is_loopback()))
}
fn own_addresses(endpoint: &Endpoint) -> Vec<SocketAddr> {
    let mut out: Vec<_> = endpoint
        .addr()
        .ip_addrs()
        .copied()
        .filter(|a| private_v4(*a))
        .collect();
    out.sort_unstable();
    out.dedup();
    out.truncate(ADDRESSES);
    out
}
fn query() -> Result<Vec<u8>> {
    let mut message = Message::new(0, MessageType::Query, OpCode::Query);
    message.add_query(Query::query(service()?, RecordType::PTR));
    Ok(message.to_vec()?)
}
fn announcement(id: EndpointId, addresses: &[SocketAddr]) -> Result<Vec<u8>> {
    ensure!(addresses.len() <= ADDRESSES, "Local announcement cap");
    let mut message = Message::response(0, OpCode::Query);
    for address in addresses {
        let SocketAddr::V4(address) = address else {
            bail!("Local announcement IPv4 only")
        };
        ensure!(
            private_v4(SocketAddr::V4(*address)),
            "Local announcement address"
        );
        let target = target(id, address.port())?;
        message.add_answer(Record::from_rdata(
            instance(id)?,
            0,
            RData::SRV(rdata::SRV::new(0, 0, address.port(), target.clone())),
        ));
        message.add_additional(Record::from_rdata(
            target,
            0,
            RData::A(rdata::A::from(*address.ip())),
        ));
    }
    let raw = message.to_vec()?;
    ensure!(raw.len() <= PACKET, "Local announcement packet cap");
    Ok(raw)
}
fn announcement_on_interface(
    id: EndpointId,
    addresses: &[SocketAddr],
    interface: Ipv4Addr,
) -> Result<Vec<u8>> {
    let local: Vec<_> = addresses
        .iter()
        .copied()
        .filter(|a| matches!(a,SocketAddr::V4(a) if *a.ip()==interface))
        .collect();
    announcement(id, &local)
}
enum Received {
    Query,
    Candidate(Vec<SocketAddr>),
}
fn decode(raw: &[u8], source: Ipv4Addr, expected: Option<EndpointId>) -> Option<Received> {
    if raw.len() < 12 || raw.len() > PACKET {
        return None;
    }
    let count = |i| u16::from_be_bytes([raw[i], raw[i + 1]]) as usize;
    if count(4) > 2 || count(8) != 0 || count(6) + count(10) > 32 {
        return None;
    }
    let message = Message::from_vec(raw).ok()?;
    if message.message_type == MessageType::Query {
        let service = service().ok()?;
        return message
            .queries
            .iter()
            .any(|q| {
                q.query_class == DNSClass::IN
                    && q.query_type == RecordType::PTR
                    && q.name == service
            })
            .then_some(Received::Query);
    }
    let expected = expected?;
    let wanted = instance(expected).ok()?;
    let mut addresses = Vec::new();
    for record in &message.answers {
        if record.name != wanted || record.dns_class != DNSClass::IN {
            continue;
        }
        let RData::SRV(srv) = &record.data else {
            continue;
        };
        if srv.port == 0 || srv.target != target(expected, srv.port).ok()? {
            continue;
        }
        for additional in &message.additionals {
            if additional.dns_class != DNSClass::IN || additional.name != srv.target {
                continue;
            }
            let RData::A(ip) = &additional.data else {
                continue;
            };
            // Only a private address actually sourcing this datagram is useful
            // for this IPv4 LAN path. Never dial an arbitrary advertised target.
            let address = SocketAddr::V4(SocketAddrV4::new(ip.0, srv.port));
            if ip.0 == source && private_v4(address) && !addresses.contains(&address) {
                if addresses.len() == ADDRESSES {
                    return None;
                }
                addresses.push(address);
            }
        }
    }
    addresses.sort_unstable();
    (!addresses.is_empty()).then_some(Received::Candidate(addresses))
}
#[derive(Clone, Debug)]
struct Candidate {
    addresses: Vec<SocketAddr>,
    seen: Instant,
}
pub(super) struct Shared {
    expected: Mutex<std::collections::BTreeSet<EndpointId>>,
    current: watch::Sender<std::collections::BTreeMap<EndpointId, Candidate>>,
    wake: Option<Arc<tokio::sync::Notify>>,
    wakes: Mutex<std::collections::BTreeMap<EndpointId, Arc<tokio::sync::Notify>>>,
}
impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BoundedSavedPeerLookup")
    }
}
impl Shared {
    fn new(expected: Option<EndpointId>) -> Self {
        Self {
            expected: Mutex::new(expected.into_iter().collect()),
            current: watch::channel(std::collections::BTreeMap::new()).0,
            wake: None,
            wakes: Mutex::new(std::collections::BTreeMap::new()),
        }
    }
    pub(super) fn expect(&self, expected: Option<EndpointId>) {
        let _ = self.expect_many(expected.into_iter().map(|id| (id, None)).collect());
    }
    pub(super) fn expect_many(
        &self,
        saved: Vec<(EndpointId, Option<Arc<tokio::sync::Notify>>)>,
    ) -> Result<()> {
        ensure!(saved.len() <= 4, "Saved local endpoint capacity");
        let ids: std::collections::BTreeSet<_> = saved.iter().map(|(id, _)| *id).collect();
        ensure!(ids.len() == saved.len(), "Duplicate saved endpoint");
        let mut old = self
            .expected
            .lock()
            .map_err(|_| anyhow::anyhow!("Local lookup unavailable"))?;
        let mut wakes = self
            .wakes
            .lock()
            .map_err(|_| anyhow::anyhow!("Local lookup wake unavailable"))?;
        *wakes = saved
            .into_iter()
            .filter_map(|(id, wake)| wake.map(|w| (id, w)))
            .collect();
        if *old != ids {
            *old = ids;
            self.current.send_if_modified(|cache| {
                let before = cache.len();
                cache.retain(|id, _| old.contains(id));
                cache.len() != before
            });
        }
        Ok(())
    }
    fn notify(&self, id: EndpointId) {
        if let Ok(wakes) = self.wakes.lock()
            && let Some(wake) = wakes.get(&id)
        {
            wake.notify_one();
        }
        if let Some(wake) = &self.wake {
            wake.notify_one();
        }
    }
    fn invalidate(&self) {
        let old = self.current.send_replace(std::collections::BTreeMap::new());
        for id in old.keys() {
            self.notify(*id);
        }
    }
    fn observed_addresses(&self) -> Vec<SocketAddr> {
        let mut out: Vec<_> = self
            .current
            .borrow()
            .values()
            .flat_map(|c| c.addresses.iter().copied())
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
    pub(super) fn address(&self, id: EndpointId) -> Option<EndpointAddr> {
        if !self.expected.lock().ok()?.contains(&id) {
            return None;
        }
        let c = self.current.borrow().get(&id)?.clone();
        if c.seen.elapsed() >= LIFETIME {
            return None;
        }
        Some(EndpointAddr::new(id).with_addrs(c.addresses.into_iter().map(iroh::TransportAddr::Ip)))
    }
    fn receive(&self, raw: &[u8], source: Ipv4Addr, now: Instant) -> Option<bool> {
        if matches!(decode(raw, source, None), Some(Received::Query)) {
            return Some(true);
        }
        let expected = self.expected.lock().ok()?;
        for id in expected.iter().copied() {
            if let Some(Received::Candidate(addresses)) = decode(raw, source, Some(id)) {
                let changed = self.current.send_if_modified(|cache| {
                    if let Some(old) = cache.get_mut(&id)
                        && old.addresses == addresses
                    {
                        old.seen = now;
                        return false;
                    }
                    cache.insert(
                        id,
                        Candidate {
                            addresses,
                            seen: now,
                        },
                    );
                    true
                });
                if changed {
                    self.notify(id);
                }
                return Some(false);
            }
        }
        None
    }
    fn expire(&self, now: Instant) {
        let mut removed = Vec::new();
        self.current.send_if_modified(|cache| {
            cache.retain(|id, c| {
                let keep = now.saturating_duration_since(c.seen) < LIFETIME;
                if !keep {
                    removed.push(*id);
                }
                keep
            });
            !removed.is_empty()
        });
        for id in removed {
            self.notify(id);
        }
    }
}
impl AddressLookup for Shared {
    fn resolve(
        &self,
        id: EndpointId,
    ) -> Option<Pin<Box<dyn Stream<Item = std::result::Result<Item, LookupError>> + Send>>> {
        if !self.expected.lock().ok()?.contains(&id) {
            return None;
        }
        let rx = self.current.subscribe();
        Some(Box::pin(stream::unfold(
            (rx, true),
            move |(mut rx, first)| async move {
                let mut first = first;
                loop {
                    if !first && rx.changed().await.is_err() {
                        return None;
                    }
                    first = false;
                    let c = rx.borrow_and_update().get(&id).cloned();
                    if let Some(c) = c
                        && c.seen.elapsed() < LIFETIME
                    {
                        let data = iroh::endpoint_info::EndpointData::from(
                            c.addresses
                                .into_iter()
                                .collect::<std::collections::BTreeSet<_>>(),
                        );
                        let item = Item::new(
                            iroh::endpoint_info::EndpointInfo::from_parts(id, data),
                            SOURCE,
                            None,
                        );
                        return Some((Ok(item), (rx, false)));
                    }
                }
            },
        )))
    }
}
#[path = "local_discovery/socket.rs"]
mod socket;
pub(super) use socket::Discovery;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_contact_local_lookup_keeps_four_saved_candidates_private_and_scoped() -> Result<()> {
        let ids: Vec<_> = (1..=5)
            .map(|n| SecretKey::from_bytes(&[n; 32]).public())
            .collect();
        let wakes: Vec<_> = (0..4)
            .map(|_| Arc::new(tokio::sync::Notify::new()))
            .collect();
        let shared = Shared::new(None);
        shared.expect_many((0..4).map(|i| (ids[i], Some(wakes[i].clone()))).collect())?;
        let ip = Ipv4Addr::LOCALHOST;
        let now = Instant::now();
        for i in 0..4 {
            ensure!(shared.receive(&sdk_wire(ids[i], 4242 + i as u16, ip), ip, now) == Some(false));
        }
        ensure!(shared.current.borrow().len() == 4 && shared.address(ids[4]).is_none());
        for _ in 0..100 {
            ensure!(
                shared
                    .receive(&sdk_wire(ids[4], 9999, ip), ip, now)
                    .is_none()
            );
        }
        ensure!(
            shared
                .expect_many(ids.iter().map(|id| (*id, None)).collect())
                .is_err()
                && shared.current.borrow().len() == 4,
            "Fifth endpoint changed prior candidates"
        );
        for i in 0..4 {
            ensure!(
                shared
                    .address(ids[i])
                    .context("Saved endpoint")?
                    .ip_addrs()
                    .eq(std::iter::once(&SocketAddr::V4(SocketAddrV4::new(
                        ip,
                        4242 + i as u16
                    ))))
            );
        }
        shared.expect_many(vec![(ids[1], Some(wakes[1].clone()))])?;
        ensure!(
            shared.current.borrow().len() == 1
                && shared.address(ids[1]).is_some()
                && shared.address(ids[0]).is_none()
        );
        shared.expire(now + LIFETIME);
        ensure!(shared.current.borrow().is_empty());
        println!(
            "CONTACT_LOOKUP saved_cap=4 foreign_not_retained=true no_directory_broadcast=true exact_endpoint_routing=true"
        );
        Ok(())
    }

    // Independent wire fixture: SDK swarm-discovery0.6 emits one SRV answer
    // and A additional with TTL0, not TXT/account/capability data. Construct
    // DNS bytes directly, without calling our encoder or a DNS packet builder.
    fn sdk_wire(id: EndpointId, port: u16, ip: Ipv4Addr) -> Vec<u8> {
        fn name(raw: &mut Vec<u8>, name: &str) {
            for label in name.split('.') {
                raw.push(label.len() as u8);
                raw.extend_from_slice(label.as_bytes());
            }
            raw.push(0);
        }
        fn record(raw: &mut Vec<u8>, owner: &str, kind: u16, body: &[u8]) {
            name(raw, owner);
            raw.extend_from_slice(&kind.to_be_bytes());
            raw.extend_from_slice(&1u16.to_be_bytes());
            raw.extend_from_slice(&0u32.to_be_bytes());
            raw.extend_from_slice(&(body.len() as u16).to_be_bytes());
            raw.extend_from_slice(body);
        }
        let id = data_encoding::BASE32_NOPAD
            .encode(id.as_bytes())
            .to_ascii_lowercase();
        let host = format!("{id}-{port}.local");
        let owner = format!("{id}._irohv1._udp.local");
        let mut raw = vec![0, 0, 0x80, 0, 0, 0, 0, 1, 0, 0, 0, 1];
        let mut srv = vec![0, 0, 0, 0];
        srv.extend_from_slice(&port.to_be_bytes());
        name(&mut srv, &host);
        record(&mut raw, &owner, 33, &srv);
        record(&mut raw, &host, 1, &ip.octets());
        raw
    }
    #[test]
    fn usable_peer_local_discovery_bounds_sdk_wire_and_single_saved_peer() -> Result<()> {
        let id = SecretKey::from_bytes(&[17; 32]).public();
        let other = SecretKey::from_bytes(&[18; 32]).public();
        let ip = Ipv4Addr::LOCALHOST;
        let raw = sdk_wire(id, 4242, ip);
        let shared = Shared::new(Some(id));
        let mut rx = shared.current.subscribe();
        let now = Instant::now();
        ensure!(shared.receive(&raw, ip, now) == Some(false));
        ensure!(shared.address(id).is_some() && shared.address(other).is_none());
        rx.borrow_and_update();
        for _ in 0..1000 {
            shared.receive(&raw, ip, now);
            shared.receive(&sdk_wire(other, 4242, ip), ip, now);
        }
        ensure!(
            !rx.has_changed()?
                && shared
                    .current
                    .borrow()
                    .get(&id)
                    .context("Candidate")?
                    .addresses
                    .len()
                    == 1
        );
        ensure!(shared.receive(&sdk_wire(id, 0, ip), ip, now).is_none());
        ensure!(
            shared
                .receive(&raw, Ipv4Addr::new(192, 168, 0, 99), now)
                .is_none()
        );
        let mut counts = raw.clone();
        counts[6] = 255;
        counts[7] = 255;
        ensure!(shared.receive(&counts, ip, now).is_none());
        ensure!(shared.receive(&vec![0; PACKET + 1], ip, now).is_none());
        ensure!(
            shared
                .receive(
                    &[0xc0, 0, 0xc0, 0, 0xc0, 0, 0xc0, 0, 0xc0, 0, 0xc0, 0],
                    ip,
                    now
                )
                .is_none()
        );
        shared.expire(now + LIFETIME);
        ensure!(shared.current.borrow().is_empty());
        shared.receive(&raw, ip, now);
        shared.expect(Some(other));
        ensure!(shared.current.borrow().is_empty());
        ensure!(shared.resolve(id).is_none());
        let emitted = announcement(id, &[SocketAddr::V4(SocketAddrV4::new(ip, 4242))])?;
        let parsed = Message::from_vec(&emitted)?;
        ensure!(
            parsed
                .answers
                .iter()
                .all(|r| matches!(r.data, RData::SRV(_)))
        );
        ensure!(
            parsed
                .additionals
                .iter()
                .all(|r| matches!(r.data, RData::A(_)))
        );
        ensure!(parsed.answers.len() + parsed.additionals.len() == 2);
        let other_ip = Ipv4Addr::new(192, 168, 0, 42);
        let private = announcement_on_interface(
            id,
            &[
                SocketAddr::V4(SocketAddrV4::new(ip, 4242)),
                SocketAddr::V4(SocketAddrV4::new(other_ip, 4242)),
            ],
            ip,
        )?;
        let private = Message::from_vec(&private)?;
        ensure!(
            private
                .additionals
                .iter()
                .all(|r| matches!(&r.data,RData::A(a) if a.0==ip)),
            "Another interface address was broadcast"
        );
        Ok(())
    }
    #[tokio::test]
    async fn usable_peer_local_discovery_spoofed_address_still_requires_tls_endpoint() -> Result<()>
    {
        let wanted = SecretKey::from_bytes(&[19; 32]).public();
        let wrong = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(SecretKey::from_bytes(&[20; 32]))
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")?
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await?;
        let address = *wrong
            .addr()
            .ip_addrs()
            .next()
            .context("Wrong endpoint address")?;
        let shared = Shared::new(Some(wanted));
        let SocketAddr::V4(address) = address else {
            bail!("IPv4 fixture")
        };
        shared.receive(
            &sdk_wire(wanted, address.port(), *address.ip()),
            *address.ip(),
            Instant::now(),
        );
        let accepting = tokio::spawn({
            let wrong = wrong.clone();
            async move {
                let incoming = wrong.accept().await.context("Incoming")?;
                match incoming.await {
                    Ok(connection) => Ok::<_, anyhow::Error>(connection.accept_bi().await.is_ok()),
                    Err(_) => Ok(false),
                }
            }
        });
        let client = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")?
            .bind()
            .await?;
        let result = timeout(
            Duration::from_secs(3),
            client.connect(shared.address(wanted).context("Candidate")?, ALPN),
        )
        .await?;
        ensure!(
            result.is_err(),
            "Unauthenticated address changed TLS endpoint identity"
        );
        client.close().await;
        wrong.close().await;
        ensure!(!timeout(Duration::from_secs(2), accepting).await???);
        Ok(())
    }
}
