//! Bounded recovery framing over an already selected Iroh connection. These
//! frames cannot be interpreted as any ordinary Direct or room transport.
#[cfg(test)]
#[path = "recovery_stream_tests.rs"]
mod tests;

use anyhow::{Result, ensure};
use iroh::{
    EndpointAddr, EndpointId, RelayUrl,
    endpoint::{Connection, RecvStream, SendStream},
};
use kilogram_protocol::{
    groups_v1::{self as wire, Id},
    recovery_direct_v1::{self as direct, Action, Session, Subject},
    recovery_route_v1::{Address, Hint, Use},
};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use zeroize::Zeroizing;

use crate::{RoutePolicy, ordered2::FreshRoute2};

const EXPORTER: &[u8] = b"EXPORTER-kilogram-recovery-1";

/// Route hints select where to attempt the new authenticated handshake.
/// They never establish authority or allow a fallback across modes.
pub fn remote(route: &FreshRoute2, hint: &Hint, purpose: Use, wall: u64) -> Result<EndpointAddr> {
    ensure!(
        hint.purpose == purpose && (hint.issued..hint.expires).contains(&wall),
        "recovery hint no longer current"
    );
    remote_address(route, hint.endpoint, &hint.address)
}

pub fn remote_address(route: &FreshRoute2, endpoint: Id, hint: &Address) -> Result<EndpointAddr> {
    let policy = route.effective()?;
    let mut address = EndpointAddr::new(EndpointId::from_bytes(&endpoint)?);
    match hint {
        Address::Ip(ips) => {
            ensure!(
                policy != RoutePolicy::RelayOnly && !ips.is_empty(),
                "recovery direct path prohibited"
            );
            for socket in ips.iter() {
                let ip = socket.ip();
                let allowed = if let Some(lan) = route.lan() {
                    ip == IpAddr::V4(lan.peer())
                } else if route.is_internet() {
                    public_unicast(ip)
                } else {
                    route
                        .base()
                        .bind
                        .is_some_and(|bind| bind.ip().is_loopback() && ip.is_loopback())
                };
                ensure!(
                    allowed && socket.port() != 0,
                    "recovery address outside selected route"
                );
                address = address.with_ip_addr(*socket);
            }
        }
        Address::Relay(bytes) => {
            let url = std::str::from_utf8(bytes)?;
            ensure!(
                policy != RoutePolicy::DirectOnly && route.base().relay.as_deref() == Some(url),
                "recovery relay outside selected route"
            );
            address = address.with_relay_url(url.parse::<RelayUrl>()?);
        }
    }
    Ok(address)
}

fn public_unicast(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [first, second, ..] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && first != 0
                && first < 224
                && !(first == 100 && (64..=127).contains(&second))
        }
        IpAddr::V6(ip) => ip.octets()[0] & 0xe0 == 0x20,
    }
}

/// Both roles pass challenges in coordinator/partner order. For ReadOutcome
/// the same Subject has a fresh TLS exporter and endpoints after reconnect.
pub fn session(
    connection: &Connection,
    local: Id,
    subject: Subject,
    action: Action,
    challenges: [Id; 2],
) -> Result<Session> {
    ensure!(
        connection.alpn() == direct::ALPN,
        "unexpected recovery ALPN"
    );
    let mut endpoints = [*connection.remote_id().as_bytes(); 2];
    endpoints[subject.role.index()] = local;
    let mut bytes = Zeroizing::new([0; 32]);
    let context = wire::encode(
        &(
            subject.request,
            subject.intent,
            subject.generation,
            action,
            endpoints,
            challenges,
        ),
        direct::CONTROL_CAP,
    )?;
    connection
        .export_keying_material(&mut *bytes, EXPORTER, &context)
        .map_err(|_| anyhow::anyhow!("recovery exporter unavailable"))?;
    let exporter = wire::digest(EXPORTER, bytes.as_slice());
    Ok(Session {
        subject,
        action,
        endpoints,
        challenges,
        exporter,
    })
}

pub async fn send_direct<T: Serialize>(
    stream: &mut SendStream,
    body: &T,
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    send_bounded(stream, body, direct::CONTROL_CAP, check).await
}

pub async fn send_room_control<T: Serialize>(stream: &mut SendStream, body: &T, check: impl Fn() -> Result<()>) -> Result<()> {
    send_bounded(stream, body, ROOM_CONTROL_CAP, check).await
}

const ROOM_CONTROL_CAP: usize = wire::MAX_CONTROL + 24 * 1024;
const RESUME_CONTROL_CAP: usize = 3 * wire::MAX_CONTROL + 48 * 1024;

pub async fn send_resume_control<T: Serialize>(stream: &mut SendStream, body: &T, check: impl Fn() -> Result<()>) -> Result<()> {
    send_bounded(stream, body, RESUME_CONTROL_CAP, check).await
}

pub async fn read_resume_control<T: Serialize + for<'a> Deserialize<'a>>(stream: &mut RecvStream) -> Result<T> {
    read_bounded(stream, RESUME_CONTROL_CAP).await
}

async fn send_bounded<T: Serialize>(stream: &mut SendStream, body: &T, cap: usize, check: impl Fn() -> Result<()>) -> Result<()> {
    let encoded = Zeroizing::new(wire::encode(body, cap)?);
    check()?;
    stream
        .write_all(&(encoded.len() as u32).to_be_bytes())
        .await?;
    check()?;
    stream.write_all(&encoded).await?;
    Ok(())
}

pub async fn read_direct<T: Serialize + for<'a> Deserialize<'a>>(
    stream: &mut RecvStream,
) -> Result<T> {
    read_bounded(stream, direct::CONTROL_CAP).await
}

pub async fn read_room_control<T: Serialize + for<'a> Deserialize<'a>>(stream: &mut RecvStream) -> Result<T> {
    read_bounded(stream, ROOM_CONTROL_CAP).await
}

async fn read_bounded<T: Serialize + for<'a> Deserialize<'a>>(stream: &mut RecvStream, cap: usize) -> Result<T> {
    let mut length = [0; 4];
    stream.read_exact(&mut length).await?;
    let len = u32::from_be_bytes(length) as usize;
    ensure!(
        (1..=cap).contains(&len),
        "recovery frame bound"
    );
    let mut frame = Zeroizing::new(vec![0; len]);
    stream.read_exact(&mut frame).await?;
    Ok(wire::decode(&frame, cap)?)
}

/// Room control uses the same bounded recovery ALPN and transport lifecycle.
/// Its purpose, participants and actual TLS fields occupy a distinct context.
pub fn room_session(
    connection: &Connection,
    local: Id,
    selected: kilogram_protocol::recovery_room_v1::SessionBinding,
    side: kilogram_protocol::recovery_room_v1::Side,
    challenges: [Id; 2],
) -> Result<kilogram_protocol::recovery_room_v1::SessionProof> {
    use kilogram_protocol::recovery_room_v1::SessionProof;
    const ROOM_EXPORTER: &[u8] = b"EXPORTER-kilogram-room-recovery-1";
    ensure!(
        connection.alpn() == direct::ALPN,
        "unexpected recovery ALPN"
    );
    let mut endpoints = [*connection.remote_id().as_bytes(); 2];
    endpoints[side.index()] = local;
    let context = wire::encode(&(selected, endpoints, challenges), direct::CONTROL_CAP)?;
    let mut material = Zeroizing::new([0; 32]);
    connection
        .export_keying_material(&mut *material, ROOM_EXPORTER, &context)
        .map_err(|_| anyhow::anyhow!("room recovery exporter unavailable"))?;
    let exporter = wire::digest(ROOM_EXPORTER, material.as_slice());
    Ok(SessionProof {
        selected,
        side,
        endpoints,
        challenges,
        exporter,
    })
}

