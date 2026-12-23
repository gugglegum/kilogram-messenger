//! Private, short-lived rendezvous hints. They cannot authenticate the peer.
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::groups_v1::{self as wire, Error, Id, Limited, Result};
use crate::ordered_dialog_v2::canonical_runtime_relay;

pub const VALUE_CAP: usize = 900;
const VERSION: u8 = 1;
const NONCE_BYTES: usize = 24;
const MAX_LIFETIME: u64 = 20 * 60;
const MAX_RELAY_BYTES: usize = 512;
const DOMAIN: &[u8] = b"kilogram/account-recovery/dht/1";

/// Only used inside the Vault's encrypted records or the authenticated control stream.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(try_from = "UnvalidatedReadKey")]
pub struct ReadKey {
    record: Id,
    sealing: Id,
}

#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
struct UnvalidatedReadKey {
    record: Id,
    sealing: Id,
}

impl TryFrom<UnvalidatedReadKey> for ReadKey {
    type Error = Error;

    fn try_from(unchecked: UnvalidatedReadKey) -> Result<Self> {
        Self::new(unchecked.record, unchecked.sealing)
    }
}

impl ReadKey {
    pub fn shares_material(&self, other: &Self) -> bool {
        self.record == other.record || self.sealing == other.sealing
    }

    pub fn new(record: Id, sealing: Id) -> Result<Self> {
        if record == [0; 32] || sealing == [0; 32] {
            return Err(Error::Binding);
        }
        Ok(Self { record, sealing })
    }

    pub fn record_key(&self) -> &Id {
        &self.record
    }

    pub fn commitment(&self) -> Result<Id> {
        let subject = Zeroizing::new(wire::encode(self, 64)?);
        Ok(wire::digest(b"kg/recovery/route-key/v1", &subject))
    }
}

/// Exact local slot and generation expected by the authenticated preparation.
#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    pub slot: Id,
    pub generation: u64,
    pub destination: u8,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum Use {
    Prepare,
    ReadOutcome,
    Continue,
    ContinueCreator,
    ReadReturnedMember,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum Address {
    Ip(Limited<SocketAddr, 2>),
    Relay(Limited<u8, MAX_RELAY_BYTES>),
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Hint {
    pub binding: Binding,
    pub purpose: Use,
    pub endpoint: Id,
    pub address: Address,
    pub issued: u64,
    pub expires: u64,
}

impl Hint {
    fn validate(&self, expected: Binding) -> Result<()> {
        let binding = self.binding;
        if binding != expected
            || binding.slot == [0; 32]
            || binding.destination > 1
            || self.endpoint == [0; 32]
            || !self
                .expires
                .checked_sub(self.issued)
                .is_some_and(|age| (1..=MAX_LIFETIME).contains(&age))
        {
            return Err(Error::Binding);
        }
        self.address.validate_shape()
    }
}

impl Address {
    pub(crate) fn validate_shape(&self) -> Result<()> {
        match self {
            Address::Ip(ips) => {
                if ips.is_empty() || ips.iter().enumerate().any(|(i, address)| {
                    address.port() == 0 || address.ip().is_unspecified()
                        || address.ip().is_multicast() || ips[..i].contains(address)
                        || matches!(address, SocketAddr::V6(v6) if v6.scope_id() != 0 || v6.flowinfo() != 0)
                }) {
                    return Err(Error::Binding);
                }
            }
            Address::Relay(url) => {
                let url = std::str::from_utf8(url).map_err(|_| Error::Encoding)?;
                canonical_runtime_relay(url).map_err(|_| Error::Binding)?;
            }
        }
        Ok(())
    }
}

fn aad(record: &Id, binding: Binding, seq: i64) -> Result<Vec<u8>> {
    if seq < 1 {
        return Err(Error::Binding);
    }
    let mut value = DOMAIN.to_vec();
    value.push(VERSION);
    value.extend_from_slice(record);
    value.extend_from_slice(&wire::encode(&binding, 64)?);
    value.extend_from_slice(&seq.to_be_bytes());
    Ok(value)
}

pub fn seal(key: &ReadKey, hint: &Hint, seq: i64, wall: u64) -> Result<Vec<u8>> {
    hint.validate(hint.binding)?;
    if !(hint.issued..hint.expires).contains(&wall) {
        return Err(Error::Binding);
    }
    let plain = Zeroizing::new(wire::encode(hint, VALUE_CAP - 1 - NONCE_BYTES - 16)?);
    let aad = aad(&key.record, hint.binding, seq)?;
    let mut nonce = [0; NONCE_BYTES];
    getrandom::fill(&mut nonce).map_err(|_| Error::Binding)?;
    let cipher = XChaCha20Poly1305::new((&key.sealing).into());
    let sealed = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &plain,
                aad: &aad,
            },
        )
        .map_err(|_| Error::Binding)?;
    let mut value = Vec::with_capacity(1 + NONCE_BYTES + sealed.len());
    value.push(VERSION);
    value.extend_from_slice(&nonce);
    value.extend_from_slice(&sealed);
    Ok(value)
}

/// A checked record may have expired. This permits examining its sequence
/// before publication. Admission to a connection always needs a fresh hint
/// and separate proof of device or room authority.
pub fn authenticate(key: &ReadKey, binding: Binding, seq: i64, value: &[u8]) -> Result<Hint> {
    if value.len() <= 1 + NONCE_BYTES + 16 || value.len() > VALUE_CAP || value[0] != VERSION {
        return Err(Error::Encoding);
    }
    let aad = aad(&key.record, binding, seq)?;
    let cipher = XChaCha20Poly1305::new((&key.sealing).into());
    let plain = Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(&value[1..1 + NONCE_BYTES]),
                Payload {
                    msg: &value[1 + NONCE_BYTES..],
                    aad: &aad,
                },
            )
            .map_err(|_| Error::Binding)?,
    );
    let hint: Hint = wire::decode(&plain, VALUE_CAP)?;
    hint.validate(binding)?;
    Ok(hint)
}
