//! Account-scoped local IPC. No numeric UI selector or network authority.
use super::{RuntimeIpcCommand, RuntimeIpcDescriptor, RuntimeIpcResponse};
use anyhow::{Result, ensure};
use kilogram_identity::{AccountId, DeviceId};
use kilogram_protocol::ordered_dialog_v2::{self as wire, Value, a, b, u};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub mod preview;
/// A refusal received from the retained authenticated owner, as distinct from
/// a transport/decode failure whose commit outcome is unknown. Wire unchanged.
#[derive(Debug)]
pub struct AccountCommandRefusal {
    message: String,
}
impl AccountCommandRefusal {
    pub fn stale_generation(&self) -> bool {
        self.message == "stale generation"
    }
}
impl std::fmt::Display for AccountCommandRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "account IPC operation refused: {}", self.message)
    }
}
impl std::error::Error for AccountCommandRefusal {}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile3Document {
    pub version: u8,
    pub profile_mode: String,
    pub home: std::path::PathBuf,
    pub public: kilogram_bootstrap_contract::AccountBootstrapPublic,
    pub ipc_file: std::path::PathBuf,
    pub locator_directory: std::path::PathBuf,
    pub route: super::ordered2::ProfileRoute2,
}
impl Profile3Document {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 3
                && self.profile_mode == kilogram_bootstrap_contract::ACCOUNT_BOOTSTRAP_MODE,
            "account profile version"
        );
        self.public.validate()?;
        ensure!(
            self.home.is_absolute()
                && self.public.workspace_dir.parent() == Some(self.home.as_path())
                && self.ipc_file == self.home.join("account-connection/ipc.json")
                && self.locator_directory == self.home.join("account-connection/locators")
                && self.route.lan_peer_ipv4.is_none(),
            "account public paths/route"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextRef3 {
    pub relationship: String,
    pub context: String,
}
impl ContextRef3 {
    pub fn validate(&self) -> Result<()> {
        super::ordered2::id(&self.relationship)?;
        super::ordered2::id(&self.context)?;
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryPreparationView {
    pub target: ContextRef3,
    pub permission: Option<String>,
    pub displayed: Option<String>,
    pub waiting: bool,
    pub expired: bool,
    #[serde(default)]
    pub renew_after_replacement: bool,
    pub approved: bool,
    pub ready: bool,
    pub can_cancel: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "choice", rename_all = "kebab-case", deny_unknown_fields)]
pub enum RecoveryPrepareAction {
    Allow { previous: Option<String> },
    Approve { displayed: String },
    Cancel { permission: String },
}
#[derive(Clone)]
pub struct Client3 {
    descriptor: RuntimeIpcDescriptor,
    expected: (AccountId, DeviceId),
}
impl Client3 {
    pub fn new(
        descriptor: RuntimeIpcDescriptor,
        account: AccountId,
        device: DeviceId,
    ) -> Result<Self> {
        descriptor.verify()?;
        ensure!(
            descriptor.account_id() == account && descriptor.device_id() == device,
            "account IPC identity"
        );
        Ok(Self {
            descriptor,
            expected: (account, device),
        })
    }
    pub fn descriptor(&self) -> &RuntimeIpcDescriptor {
        &self.descriptor
    }
    async fn frame(&self, opcode: u64, fields: Vec<Value>) -> Result<Value> {
        let mut f = vec![u(3), u(opcode)];
        f.extend(fields);
        let response = tokio::time::timeout(
            Duration::from_secs(8),
            super::call_with_descriptor(
                &self.descriptor,
                self.expected,
                RuntimeIpcCommand::OrderedDialog {
                    request: wire::encode(&a(f), 32 * 1024)?,
                },
            ),
        )
        .await??;
        let response = match response {
            RuntimeIpcResponse::OrderedDialog { response } => response,
            RuntimeIpcResponse::Error { message } => {
                return Err(AccountCommandRefusal { message }.into());
            }
            other => anyhow::bail!("account IPC unexpected response: {other:?}"),
        };
        let v = wire::decode(&response, 48 * 1024)?;
        let f = v.fields(3)?;
        ensure!(
            f[0].uint()? == 3 && f[1].uint()? == opcode,
            "account IPC reply binding"
        );
        Ok(f[2].clone())
    }
    /// The owner accepts only its closed, strictly decoded domain commands.
    /// Larger catalogue/CAS payloads reuse its ONE bounded public transfer.
    pub async fn command(&self, command: serde_json::Value) -> Result<serde_json::Value> {
        let raw = serde_json::to_vec(&command)?;
        ensure!(
            !raw.is_empty() && raw.len() <= 96 * 1024,
            "account command cap"
        );
        let v = if raw.len() <= 24 * 1024 {
            self.frame(1, vec![b(raw)]).await?
        } else {
            let id = self
                .frame(2, vec![u(raw.len() as u64), b(wire::hash(b"", &raw))])
                .await?
                .fixed::<32>()?;
            for (i, part) in raw.chunks(16 * 1024).enumerate() {
                self.frame(3, vec![b(id), u((i * 16 * 1024) as u64), b(part)])
                    .await?
                    .fields(0)?;
            }
            self.frame(4, vec![b(id)]).await?
        };
        Ok(serde_json::from_slice(v.bytes()?)?)
    }
    pub async fn pair_bytes(&self, relationship: &str) -> Result<Vec<u8>> {
        super::ordered2::id(relationship)?;
        let mut out = Vec::new();
        let mut expected = None;
        loop {
            let value=self.command(serde_json::json!({"op":"metadata","relationship":relationship,"offset":out.len()})).await?;
            let hash = value["hash"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("metadata hash"))?
                .to_owned();
            ensure!(
                expected.as_ref().is_none_or(|old| old == &hash),
                "metadata changed during read"
            );
            expected = Some(hash.clone());
            let size = value["length"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("metadata length"))? as usize;
            ensure!(size <= 96 * 1024 && out.len() <= size, "metadata cap");
            let part = value["bytes"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("metadata part"))?;
            ensure!(
                part.len() <= 8192 && part.len() % 2 == 0,
                "metadata chunk cap"
            );
            for pair in part.as_bytes().chunks_exact(2) {
                out.push(u8::from_str_radix(std::str::from_utf8(pair)?, 16)?);
            }
            ensure!(
                out.len() <= size && (!part.is_empty() || out.len() == size),
                "metadata progress"
            );
            if out.len() == size {
                ensure!(
                    *blake3::hash(&out).as_bytes() == super::ordered2::id(&hash)?,
                    "metadata digest"
                );
                return Ok(out);
            }
        }
    }
    pub async fn shutdown(&self) -> Result<()> {
        ensure!(
            matches!(
                tokio::time::timeout(
                    Duration::from_secs(5),
                    super::call_with_descriptor(
                        &self.descriptor,
                        self.expected,
                        RuntimeIpcCommand::Shutdown
                    )
                )
                .await??,
                RuntimeIpcResponse::ShutdownAccepted
            ),
            "account shutdown response"
        );
        Ok(())
    }
    pub fn blocking(&self, command: serde_json::Value) -> Result<serde_json::Value> {
        // Setup actions also run in spawn_blocking. A dedicated, joined thread
        // avoids nested-runtime entry without an unowned long-lived worker.
        let client = self.clone();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(client.command(command))
        })
        .join()
        .map_err(|_| anyhow::anyhow!("account IPC thread failed"))?
    }
    pub fn blocking_pair(&self, relationship: &str) -> Result<Vec<u8>> {
        let client = self.clone();
        let relationship = relationship.to_owned();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(client.pair_bytes(&relationship))
        })
        .join()
        .map_err(|_| anyhow::anyhow!("account IPC thread failed"))?
    }
}
