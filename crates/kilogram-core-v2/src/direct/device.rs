//! Signing and transport identities are separate. No keys cross the control
//! pipe. A missing or unreadable identity never creates a replacement.
use super::*;
use std::io::{Read, Write};
use stellar_agent_windows_identity::{dpapi_protect, dpapi_unprotect};

#[cfg(all(test, feature = "direct-tests"))]
mod tests;

const PREFIX: &[u8] = b"Kilogram-Direct-v2-1\0";

/// Another Direct owner on this machine already holds this device identity.
#[derive(Debug)]
pub struct ProfileInUse;

impl std::fmt::Display for ProfileInUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Kilogram device profile already open")
    }
}

impl std::error::Error for ProfileInUse {}

fn claim(local: DeviceId) -> Result<single_instance::SingleInstance> {
    // Windows kernel object, shared across logon sessions. Derive its name
    // from the stable public identity, never from a directory or a secret.
    // The last handle closes on process termination, including abnormal exit.
    let id = blake3::hash(local.as_bytes()).to_hex();
    let lease = single_instance::SingleInstance::new(&format!(r"Global\Kilogram.Device.{id}"))
        .context("could not claim device profile")?;
    if !lease.is_single() {
        return Err(ProfileInUse.into());
    }
    Ok(lease)
}

fn identity(file: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let mut blob = Vec::new();
    std::fs::File::open(file)?
        .take(16385)
        .read_to_end(&mut blob)?;
    ensure!((1..=16384).contains(&blob.len()), "invalid device file");
    let bytes = Zeroizing::new(dpapi_unprotect(&blob)?);
    ensure!(
        bytes.starts_with(PREFIX) && bytes.len() == PREFIX.len() + 74,
        "bad identity"
    );
    Ok(bytes)
}

impl Network {
    /// Validate and migrate a private copy without binding a network socket.
    pub fn check_copy(path: &Path) -> Result<()> {
        Self::resume(path)?;
        let bytes = identity(&path.join("device.dpapi"))?;
        let signer = DeviceIdentity::from_secret_bytes(bytes[PREFIX.len()..][..32].try_into()?);
        let _lease = claim(signer.device_id())?;
        let _profile = WindowsProfile::open(path, signer.device_id())?;
        Ok(())
    }

    pub fn resume(path: &Path) -> Result<Self> {
        let bytes = identity(&path.join("device.dpapi"))?;
        let ip = &bytes[PREFIX.len() + 66..];
        let bind = Ipv4Addr::from(<[u8; 4]>::try_from(&ip[..4])?);
        let peer = Ipv4Addr::from(<[u8; 4]>::try_from(&ip[4..])?);
        Self::restore(bind, peer)
    }
}

pub(super) async fn open(
    path: &Path,
    create: bool,
    network: Network,
    online: bool,
) -> Result<(Node, sockets::Sockets)> {
    let file = path.join("device.dpapi");
    let (signer, key, port) = if create {
        let mut secret = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *secret).map_err(|_| anyhow::anyhow!("random unavailable"))?;
        (
            DeviceIdentity::generate()?,
            iroh::SecretKey::from_bytes(&secret),
            0,
        )
    } else {
        let bytes = identity(&file)?;
        let secret = &bytes[PREFIX.len()..];
        ensure!(
            secret[66..70] == network.bind.octets() && secret[70..] == network.peer.octets(),
            "network policy differs from profile"
        );
        let port = u16::from_be_bytes(secret[64..66].try_into()?);
        ensure!(port > 0, "invalid port");
        (
            DeviceIdentity::from_secret_bytes(secret[..32].try_into()?),
            iroh::SecretKey::from_bytes(secret[32..64].try_into()?),
            port,
        )
    };
    let local = signer.device_id();
    let lease = claim(local)?;
    let (sockets, bound) = sockets::Sockets::open(key.clone(), network, port, online).await?;
    ensure!(port == 0 || port == bound, "port changed");
    let database = if create {
        WindowsProfile::create(path, local)?
    } else {
        WindowsProfile::open(path, local)?
    };
    if create {
        let mut bytes = Zeroizing::new(Vec::with_capacity(PREFIX.len() + 74));
        bytes.extend_from_slice(PREFIX);
        bytes.extend_from_slice(&*Zeroizing::new(signer.secret_bytes()));
        bytes.extend_from_slice(&*Zeroizing::new(key.to_bytes()));
        bytes.extend_from_slice(&bound.to_be_bytes());
        bytes.extend_from_slice(&network.bind.octets());
        bytes.extend_from_slice(&network.peer.octets());
        let blob = dpapi_protect(&bytes)?;
        ensure!(
            Zeroizing::new(dpapi_unprotect(&blob)?) == bytes,
            "identity readback"
        );
        let mut out = std::fs::File::create_new(file)?;
        out.write_all(&blob)?;
        out.sync_all()?;
    }
    let route = Route {
        ip: network.local_ip(),
        device: local,
        endpoint: *key.public().as_bytes(),
        port: bound,
    };
    let mut peers = BTreeMap::new();
    for (contact, active, debt, peer_read) in database.routes()? {
        contact.remote.check(local)?;
        ensure!(
            network.compatible(contact.remote.ip, contact.remote.port),
            "contact address not permitted"
        );
        let mut peer = Peer::new(contact, active, network, debt);
        peer.read.remote = peer_read;
        if debt {
            peer.open(&database, &signer)?;
        }
        peers.insert(contact.scope, peer);
    }
    Ok((
        Node {
            network,
            database,
            local: route,
            signer,
            peers,
            pool: pool::Pool::default(),
            pairing: Pairing::Idle,
            connect_back: None,
            selected: None,
            exposed: None,
            shown: Default::default(),
            serial: 0,
            online,
            network_epoch: 0,
            cards: None,
            _device_lease: lease,
        },
        sockets,
    ))
}
