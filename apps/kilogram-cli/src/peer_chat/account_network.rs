//! One endpoint key per account; contact records contain only their private
//! capability and route, DPAPI-bound to that exact account/relationship.
use super::*;
use kilogram_bootstrap_contract::AccountBootstrapPublic;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PeerNetwork {
    pub version: u8,
    pub initiator: bool,
    pub token: String,
    pub relay: String,
    pub peer: Option<String>,
    pub peer_address: Option<EndpointAddr>,
    #[serde(default, skip_serializing_if = "not_diagnostic")]
    pub diagnostic_relay_only: bool,
}
impl Drop for PeerNetwork {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.token.zeroize();
    }
}
impl PeerNetwork {
    pub fn from_legacy(s: &NetworkState) -> Self {
        Self {
            version: 2,
            initiator: s.initiator,
            token: s.token.clone(),
            relay: s.relay.clone(),
            peer: s.peer.clone(),
            peer_address: s.peer_address.clone(),
            diagnostic_relay_only: s.diagnostic_relay_only,
        }
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(self.version == 2, "Contact route version");
        kilogram_runtime_ipc::ordered2::id(&self.token)?;
        kilogram_protocol::ordered_dialog_v2::canonical_runtime_relay(&self.relay)?;
        ensure!(
            self.relay.starts_with("https://"),
            "Contact relay requires HTTPS"
        );
        if let Some(peer) = &self.peer {
            let _: EndpointId = peer.parse()?;
        }
        if let Some(address) = &self.peer_address {
            check_address(address, &self.relay)?;
            ensure!(
                Some(address.id.to_string()).as_ref() == self.peer.as_ref()
                    && address.addrs.len() <= 16,
                "Saved endpoint address binding"
            );
        }
        Ok(())
    }
}
pub(super) fn protect(raw: &[u8]) -> Result<Vec<u8>> {
    #[cfg(windows)]
    {
        Ok(stellar_agent_windows_identity::dpapi_protect(raw)?)
    }
    #[cfg(not(windows))]
    {
        Ok(raw.to_vec())
    }
}
pub(super) fn unprotect(raw: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    #[cfg(windows)]
    {
        Ok(Zeroizing::new(
            stellar_agent_windows_identity::dpapi_unprotect(raw)?,
        ))
    }
    #[cfg(not(windows))]
    {
        Ok(Zeroizing::new(raw.to_vec()))
    }
}
#[derive(Serialize)]
struct Legacy<'a> {
    version: u8,
    initiator: bool,
    key: &'a str,
    token: &'a str,
    relay: &'a str,
    peer: &'a Option<String>,
    peer_address: &'a Option<EndpointAddr>,
    #[serde(skip_serializing_if = "not_diagnostic")]
    diagnostic_relay_only: bool,
}
pub(super) fn save_legacy(home: &Path, key: &str, s: &PeerNetwork) -> Result<()> {
    let raw = Zeroizing::new(serde_json::to_vec(&Legacy {
        version: 2,
        initiator: s.initiator,
        key,
        token: &s.token,
        relay: &s.relay,
        peer: &s.peer,
        peer_address: &s.peer_address,
        diagnostic_relay_only: s.diagnostic_relay_only,
    })?);
    atomic(&home.join("peer-network.sealed"), &protect(&raw)?)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BoundPair {
    version: u8,
    account: String,
    device: String,
    claim: String,
    relationship: String,
    contexts: [String; 2],
    network: PeerNetwork,
}
pub(super) fn seal_pair(
    info: &AccountBootstrapPublic,
    relationship: &str,
    contexts: &[String; 2],
    network: &PeerNetwork,
) -> Result<String> {
    info.validate()?;
    network.validate()?;
    let bound = BoundPair {
        version: 1,
        account: info.account_id.to_string(),
        device: info.device_id.to_string(),
        claim: info.claim.clone(),
        relationship: relationship.into(),
        contexts: contexts.clone(),
        network: network.clone(),
    };
    let raw = Zeroizing::new(serde_json::to_vec(&bound)?);
    ensure!(raw.len() <= 8 * 1024, "Contact protected route cap");
    Ok(hex(&protect(&raw)?))
}
pub(super) fn open_pair(
    info: &AccountBootstrapPublic,
    relationship: &str,
    contexts: &[String; 2],
    sealed: &str,
) -> Result<PeerNetwork> {
    let bytes = kilogram_first_dialog::artifact::unhex(sealed, 16 * 1024)?;
    let raw = unprotect(&bytes)?;
    ensure!(raw.len() <= 8 * 1024, "Contact protected route cap");
    let bound: BoundPair = serde_json::from_slice(&raw)?;
    ensure!(
        bound.version == 1
            && bound.account == info.account_id.to_string()
            && bound.device == info.device_id.to_string()
            && bound.claim == info.claim
            && bound.relationship == relationship
            && bound.contexts == *contexts,
        "Protected contact route binding"
    );
    bound.network.validate()?;
    Ok(bound.network)
}
fn hex(raw: &[u8]) -> String {
    raw.iter().map(|n| format!("{n:02x}")).collect()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostNetwork {
    version: u8,
    account: String,
    device: String,
    claim: String,
    pub key: String,
    pub relay: String,
    pub diagnostic_relay_only: bool,
}
impl Drop for HostNetwork {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.key.zeroize();
    }
}
impl HostNetwork {
    pub fn fresh(
        info: &AccountBootstrapPublic,
        relay: String,
        diagnostic_relay_only: bool,
    ) -> Result<Self> {
        let host = Self {
            version: 3,
            account: info.account_id.to_string(),
            device: info.device_id.to_string(),
            claim: info.claim.clone(),
            key: artifact::id()?,
            relay,
            diagnostic_relay_only,
        };
        host.validate(info)?;
        Ok(host)
    }
    fn validate(&self, info: &AccountBootstrapPublic) -> Result<()> {
        ensure!(
            self.version == 3
                && self.account == info.account_id.to_string()
                && self.device == info.device_id.to_string()
                && self.claim == info.claim,
            "Protected account endpoint binding"
        );
        kilogram_runtime_ipc::ordered2::id(&self.key)?;
        kilogram_protocol::ordered_dialog_v2::canonical_runtime_relay(&self.relay)?;
        ensure!(
            self.relay.starts_with("https://"),
            "Account relay requires HTTPS"
        );
        Ok(())
    }
    pub fn save_new(&self, home: &Path) -> Result<()> {
        ensure!(
            !home.join("peer-network.sealed").try_exists()?,
            "Account endpoint already exists"
        );
        let raw = Zeroizing::new(serde_json::to_vec(self)?);
        let bytes = protect(&raw)?;
        // Same model's synced no-clobber publication; no second key file.
        let mut file = tempfile::NamedTempFile::new_in(home)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(home.join("peer-network.sealed"))?;
        Ok(())
    }
    pub fn load(home: &Path, info: &AccountBootstrapPublic, expected: &str) -> Result<Self> {
        let bytes = model::read(&home.join("peer-network.sealed"), 16 * 1024)?;
        ensure!(hash(&bytes) == expected, "Account network object changed");
        let raw = unprotect(&bytes)?;
        #[derive(Deserialize)]
        struct Version {
            version: u8,
        }
        let value: Version = serde_json::from_slice(&raw)?;
        let host = if value.version == 2 {
            // Read the original v1 protected object in place. Never replace or
            // copy that sole key file when converting its first relationship.
            let mut old = NetworkState::load(home)?;
            Self {
                version: 3,
                account: info.account_id.to_string(),
                device: info.device_id.to_string(),
                claim: info.claim.clone(),
                key: std::mem::take(&mut old.key),
                relay: old.relay.clone(),
                diagnostic_relay_only: old.diagnostic_relay_only,
            }
        } else {
            serde_json::from_slice(&raw)?
        };
        host.validate(info)?;
        Ok(host)
    }
}
