use mainline::{Dht, Id, MutableItem, ServerSettings, SigningKey, async_dht::AsyncDht};
use serde::{Deserialize, Serialize};
use serde_bytes::ByteBuf;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(8);

fn loopback(address: SocketAddr) -> SocketAddrV4 {
    match address {
        SocketAddr::V4(address) if address.ip().is_loopback() => address,
        _ => panic!("test topology requires IPv4 loopback"),
    }
}

async fn wait_for_port_release(address: SocketAddrV4) -> anyhow::Result<()> {
    timeout(WAIT, async {
        loop {
            if std::net::UdpSocket::bind(address).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    Ok(())
}

fn isolated_node(
    own: SocketAddrV4,
    seeds: &[SocketAddrV4],
    topology: &[SocketAddrV4],
    server: bool,
) -> anyhow::Result<AsyncDht> {
    let mut builder = Dht::builder();
    builder.isolated_loopback(own, seeds, topology);
    builder.request_timeout(Duration::from_millis(800));
    if server {
        builder.server_mode();
    } else {
        let settings = ServerSettings {
            filter: Box::new(DenyIncoming),
            max_info_hashes: 1,
            max_peers_per_info_hash: 1,
            max_immutable_values: 1,
            max_mutable_values: 1,
        };
        builder.server_settings(settings);
    }
    Ok(builder.build()?.as_async())
}

#[derive(Clone, Debug)]
struct DenyIncoming;

impl mainline::RequestFilter for DenyIncoming {
    fn allow_request(&self, _: &mainline::RequestSpecific, _: SocketAddrV4) -> bool {
        false
    }
}

#[derive(Deserialize)]
struct Request {
    t: ByteBuf,
    q: String,
}

#[derive(Serialize)]
struct ReplyBody {
    id: ByteBuf,
    nodes: ByteBuf,
    token: ByteBuf,
}

#[derive(Serialize)]
struct Reply {
    r: ReplyBody,
    t: ByteBuf,
    y: ByteBuf,
}

#[tokio::test]
async fn recovery_dht_loopback_put_get_and_learned_destination_denial() -> anyhow::Result<()> {
    let reservations = (0..3)
        .map(|_| std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)))
        .collect::<Result<Vec<_>, _>>()?;
    let addresses = reservations
        .iter()
        .map(|socket| socket.local_addr().map(loopback))
        .collect::<Result<Vec<_>, _>>()?;
    let incorrect = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
    let external = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), addresses[0].port());
    for (bind, seeds, topology) in [
        (addresses[0], &[][..], addresses.as_slice()),
        (incorrect, &addresses[1..], addresses.as_slice()),
        (addresses[0], &[external][..], addresses.as_slice()),
        (addresses[0], &addresses[1..], &[addresses[0], external][..]),
    ] {
        let error = Dht::builder()
            .isolated_loopback(bind, seeds, topology)
            .build()
            .err()
            .ok_or_else(|| anyhow::anyhow!("bad isolated topology started"))?;
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
    drop(reservations);
    let left = isolated_node(addresses[0], &addresses[1..], &addresses, true)?;
    let right = isolated_node(addresses[1], &addresses[..1], &addresses, true)?;
    let client = isolated_node(addresses[2], &addresses[..2], &addresses, false)?;
    let signing = SigningKey::from_bytes(&[11; 32]);
    let public = signing.verifying_key().to_bytes();
    let value = b"disposable opaque routing fixture";
    let item = MutableItem::new(signing, value, 1, None);
    let written = timeout(WAIT, client.put_mutable(item, None)).await??;
    anyhow::ensure!(written.stored_at > 0, "expected a real DHT write");
    let seen = timeout(WAIT, right.get_mutable_most_recent(&public, None)).await?;
    let found = match seen {
        Some(found) => found,
        None => timeout(WAIT, left.get_mutable_most_recent(&public, None))
            .await?
            .ok_or_else(|| anyhow::anyhow!("no isolated DHT value"))?,
    };
    assert_eq!(found.value(), value);
    assert_eq!(found.seq(), 1);
    drop((left, right, client));
    for address in addresses {
        wait_for_port_release(address).await?;
    }

    let seed = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let observer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let reservation = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    let bind = loopback(reservation.local_addr()?);
    let seed_address = loopback(seed.local_addr()?);
    let rejected = loopback(observer.local_addr()?);
    let mut compact = Id::from_ipv4(*rejected.ip()).as_bytes().to_vec();
    compact.extend_from_slice(&rejected.ip().octets());
    compact.extend_from_slice(&rejected.port().to_be_bytes());
    drop(reservation);
    let node = isolated_node(bind, &[seed_address], &[seed_address, bind], false)?;
    assert_eq!(timeout(WAIT, node.info()).await?.denied_destinations(), 0);
    let answer = async {
        let mut bytes = [0; 2048];
        loop {
            let (n, from) = seed.recv_from(&mut bytes).await?;
            let request: Request = serde_bencode::from_bytes(&bytes[..n])?;
            if request.q != "get" {
                continue;
            }
            let encoded = serde_bencode::to_bytes(&Reply {
                r: ReplyBody {
                    id: ByteBuf::from(Id::from_ipv4(*seed_address.ip()).as_bytes().to_vec()),
                    nodes: ByteBuf::from(compact),
                    token: ByteBuf::from(vec![9, 8, 7, 6]),
                },
                t: request.t,
                y: ByteBuf::from(b"r".to_vec()),
            })?;
            seed.send_to(&encoded, from).await?;
            return Ok::<(), anyhow::Error>(());
        }
    };
    let query = node.get_mutable_detailed(&public, None, None);
    timeout(WAIT, answer).await??;
    timeout(WAIT, query.outcome.recv()).await?;
    assert!(timeout(WAIT, node.info()).await?.denied_destinations() > 0);
    let mut unexpected = [0; 2048];
    assert!(
        timeout(
            Duration::from_millis(300),
            observer.recv_from(&mut unexpected)
        )
        .await
        .is_err()
    );
    drop(node);
    wait_for_port_release(bind).await?;
    Ok(())
}

#[tokio::test]
async fn recovery_discovery_keeps_exact_direction_and_stop_generation() -> anyhow::Result<()> {
    use crate::{
        RoutePolicy,
        ordered2::{FreshRoute2, RouteConfig2},
        recovery_discovery::{Discovery, Lookup, Outcome, Publish, ResultTicket, Topology, Work},
    };
    use kilogram_protocol::{
        groups_v1::Limited,
        recovery_route_v1::{Address, Binding, Hint, ReadKey, Use},
    };
    use zeroize::Zeroizing;

    async fn result(owner: &mut Discovery, ticket: &mut ResultTicket) -> anyhow::Result<Outcome> {
        timeout(WAIT, async {
            loop {
                if let Some(result) = owner.poll(ticket)? {
                    return Ok(result);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?
    }

    let reservations = (0..3)
        .map(|_| std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)))
        .collect::<Result<Vec<_>, _>>()?;
    let addresses = reservations
        .iter()
        .map(|socket| socket.local_addr().map(loopback))
        .collect::<Result<Vec<_>, _>>()?;
    drop(reservations);
    let left = isolated_node(addresses[0], &addresses[1..], &addresses, true)?;
    let right = isolated_node(addresses[1], &addresses[..1], &addresses, true)?;
    let topology = Topology::Isolated {
        bind: addresses[2],
        bootstrap: addresses[..2].to_vec(),
        destinations: addresses.clone(),
    };
    let route = FreshRoute2::new(
        RouteConfig2 {
            policy: RoutePolicy::DirectOnly,
            bind: Some("127.0.0.1:0".parse()?),
            relay: None,
        },
        None,
    )?;
    let relay_only = FreshRoute2::new(
        RouteConfig2 {
            policy: RoutePolicy::RelayOnly,
            bind: None,
            relay: Some("http://127.0.0.1:88/".into()),
        },
        None,
    )?;
    let lan = FreshRoute2::new(
        RouteConfig2 {
            policy: RoutePolicy::DirectOnly,
            bind: Some("192.168.56.1:0".parse()?),
            relay: None,
        },
        Some("192.168.56.2".parse()?),
    )?;

    let mut discovery = Discovery::default();
    assert!(discovery.start(&topology, &relay_only).is_err());
    assert!(discovery.start(&topology, &lan).is_err());
    let unused = std::net::UdpSocket::bind(addresses[2])?;
    drop(unused);
    discovery.start(&topology, &route)?;
    assert!(discovery.start(&topology, &route).is_err());

    let seed = [71; 32];
    let key = ReadKey::new(
        SigningKey::from_bytes(&seed).verifying_key().to_bytes(),
        [72; 32],
    )?;
    let binding = Binding {
        slot: [73; 32],
        generation: 1,
        destination: 0,
    };
    let lookup = |binding, floor, wall| Lookup {
        key: key.clone(),
        binding,
        floor,
        ceiling: 16,
        wall,
    };
    let hint = Hint {
        binding,
        purpose: Use::ReadOutcome,
        endpoint: [74; 32],
        address: Address::Ip(Limited::new(vec!["127.0.0.1:32601".parse()?])?),
        issued: 20,
        expires: 30,
    };
    let mut write = discovery.submit(Work::Publish(Box::new(Publish {
        prior: lookup(binding, 0, 20),
        reserved_sequence: 1,
        signing_seed: Zeroizing::new(seed),
        hint: hint.clone(),
    })))?;
    assert!(
        matches!(result(&mut discovery, &mut write).await?, Outcome::Published { sequence: 1, stored_at } if stored_at > 0)
    );
    let mut found = discovery.submit(Work::Lookup(lookup(binding, 1, 21)))?;
    let mut wrong = discovery.submit(Work::Lookup(lookup(
        Binding {
            generation: 2,
            ..binding
        },
        0,
        21,
    )))?;
    assert!(
        discovery
            .submit(Work::Lookup(lookup(binding, 1, 21)))
            .is_err()
    );
    assert!(
        matches!(result(&mut discovery, &mut found).await?, Outcome::Found { sequence: 1, hint: actual } if actual == hint)
    );
    assert!(matches!(
        result(&mut discovery, &mut wrong).await?,
        Outcome::NoVerifiedHint
    ));
    let mut expired = discovery.submit(Work::Lookup(lookup(binding, 1, 30)))?;
    assert!(matches!(
        result(&mut discovery, &mut expired).await?,
        Outcome::NoVerifiedHint
    ));
    let updated = Hint { issued: 30, expires: 40, ..hint.clone() };
    let mut reused = discovery.submit(Work::Publish(Box::new(Publish {
        prior: lookup(binding, 0, 30),
        reserved_sequence: 1,
        signing_seed: Zeroizing::new(seed),
        hint: updated.clone(),
    })))?;
    assert!(matches!(
        result(&mut discovery, &mut reused).await?,
        Outcome::ObservedSequence(1)
    ));
    let mut next = discovery.submit(Work::Publish(Box::new(Publish {
        prior: lookup(binding, 1, 30),
        reserved_sequence: 2,
        signing_seed: Zeroizing::new(seed),
        hint: updated.clone(),
    })))?;
    assert!(matches!(
        result(&mut discovery, &mut next).await?,
        Outcome::Published { sequence: 2, stored_at } if stored_at > 0
    ));
    let mut latest = discovery.submit(Work::Lookup(lookup(binding, 1, 31)))?;
    assert!(matches!(
        result(&mut discovery, &mut latest).await?,
        Outcome::Found { sequence: 2, hint: actual } if actual == updated
    ));

    let mut old = discovery.submit(Work::Lookup(lookup(binding, 1, 21)))?;
    discovery.stop();
    assert!(discovery.poll(&mut old).is_err());
    assert!(
        discovery
            .submit(Work::Lookup(lookup(binding, 1, 21)))
            .is_err()
    );
    wait_for_port_release(addresses[2]).await?;
    discovery.start(&topology, &route)?;
    assert!(discovery.poll(&mut old).is_err());
    discovery.stop();
    drop((left, right));
    for &address in &addresses {
        wait_for_port_release(address).await?;
    }

    // Let the actual SDK accept a lookup for a publication, then revoke the
    // one direction before releasing the bootstrap reply. The actor remains
    // alive, but the reply can no longer launch a PUT for that direction.
    let reserved = std::net::UdpSocket::bind(addresses[2])?;
    let seed_node = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let seed_address = loopback(seed_node.local_addr()?);
    let config = Topology::Isolated {
        bind: addresses[2],
        bootstrap: vec![seed_address],
        destinations: vec![addresses[2], seed_address],
    };
    drop(reserved);
    discovery.start(&config, &route)?;
    let revoked = discovery.submit(Work::Publish(Box::new(Publish {
        prior: lookup(binding, 0, 20),
        reserved_sequence: 1,
        signing_seed: Zeroizing::new(seed),
        hint,
    })))?;
    let mut buffer = [0; 2048];
    let (transaction, remote) = timeout(WAIT, async {
        loop {
            let (n, remote) = seed_node.recv_from(&mut buffer).await?;
            let request: Request = serde_bencode::from_bytes(&buffer[..n])?;
            if request.q == "get" {
                return Ok::<_, anyhow::Error>((request.t, remote));
            }
        }
    })
    .await??;
    drop(revoked);
    let reply = serde_bencode::to_bytes(&Reply {
        r: ReplyBody {
            id: ByteBuf::from(Id::from_ipv4(*seed_address.ip()).as_bytes().to_vec()),
            nodes: ByteBuf::from(Vec::new()),
            token: ByteBuf::from(vec![9, 8, 7, 6]),
        },
        t: transaction,
        y: ByteBuf::from(b"r".to_vec()),
    })?;
    seed_node.send_to(&reply, remote).await?;
    timeout(WAIT, async {
        while discovery.outstanding() != 0 {
            tokio::select! {
                received = seed_node.recv_from(&mut buffer) => {
                    let (n, _) = received?;
                    let request: Request = serde_bencode::from_bytes(&buffer[..n])?;
                    assert_ne!(request.q, "put");
                }
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    assert!(discovery.running());
    discovery.stop();
    wait_for_port_release(addresses[2]).await?;
    Ok(())
}
