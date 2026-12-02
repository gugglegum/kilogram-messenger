//! Account profile ownership and bounded, key-free conversation projections.
//! The catalogue itself lives only in the authenticated runtime repository.
use crate::{
    artifact,
    model::{self, Record, Setup, SetupOwnership},
};
use anyhow::{Context, Result, ensure};
use kilogram_bootstrap_contract::{
    ACCOUNT_BOOTSTRAP_MODE, AccountBootstrapOutput, AccountBootstrapPublic,
    ORDERED2_RECOVERY_SCOPE, Ordered2BootstrapPublic,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub const PAIR_CAP: usize = 96 * 1024;
mod bridge;
#[cfg(test)]
#[path = "account/tests.rs"]
mod tests;
pub use bridge::RuntimePairStore;
mod messaging;
pub use messaging::AccountMessenger;
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairRecord {
    pub version: u8,
    pub relationship: String,
    pub label: String,
    pub home: PathBuf,
    pub record: Record,
    pub approved: bool,
    /// DPAPI bytes, additionally bound to account/relationship before protect.
    pub sealed_network: String,
}
impl PairRecord {
    pub fn validate(&self, home: &Path, info: &AccountBootstrapPublic) -> Result<()> {
        artifact::canonical_id(&self.relationship)?;
        ensure!(
            self.version == 1
                && self.label.chars().count() <= 64
                && self.label.len() <= 120
                && !self.label.contains('/')
                && !self.label.trim().is_empty()
                && !self.label.chars().any(|c| c.is_control()),
            "contact label"
        );
        let sub = home.join("contacts").join(&self.relationship);
        ensure!(
            self.home == home || self.home == sub,
            "contact public location"
        );
        Setup::validate_record(&self.record)?;
        let expected = relationship(&self.record.invitation, &self.record.contexts)?;
        ensure!(
            expected == self.relationship
                && self.record.acknowledged
                && self.record.workspace == info.workspace_dir
                && self.record.public.as_ref() == Some(&info.pair(self.record.contexts.clone())?),
            "contact account/context projection"
        );
        ensure!(
            self.sealed_network.len() <= 32 * 1024 && self.sealed_network.len() % 2 == 0,
            "contact sealed network cap"
        );
        let _ = artifact::unhex(&self.sealed_network, 16 * 1024)?;
        ensure!(
            serde_json::to_vec(self)?.len() <= PAIR_CAP,
            "contact metadata cap"
        );
        Ok(())
    }
}
pub fn relationship(invitation: &str, contexts: &[String; 2]) -> Result<String> {
    // Same local domain as the authenticated directory; this is not authority.
    let mut h = blake3::Hasher::new();
    h.update(b"kilogram:relationship/v1\0");
    for id in [invitation, &contexts[0], &contexts[1]] {
        h.update(&kilogram_runtime_ipc::ordered2::id(id)?);
    }
    Ok(h.finalize().to_hex().to_string())
}

/// Closed writer bridge. Implementations resolve a fixed relationship and
/// descriptor; a projection never owns keys, a DB, or another profile lock.
pub trait PairStore: Send + Sync {
    fn check(&self, record: &Record) -> Result<()>;
    fn validate(&self, record: &Record) -> Result<()>;
    fn compare_exchange(&self, old: &Record, next: &Record) -> Result<()>;
    fn ready(&self, record: &Record) -> Result<Ordered2BootstrapPublic>;
    fn begin_install(&self, record: &Record) -> Result<()>;
    fn install(&self, record: &Record, raw: &[u8]) -> Result<()>;
    fn continuity(
        &self,
        record: &Record,
        action: &str,
        packet: Option<&crate::renewal_wire::Packet>,
        extra: &[std::ffi::OsString],
    ) -> Result<serde_json::Value>;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Migration {
    pub operation: String,
    pub generation: u64,
    pub old: Record,
    pub network_hash: String,
    pub pair: PairRecord,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub version: u8,
    pub profile_mode: String,
    pub local_id: String,
    pub workspace: PathBuf,
    pub public: Option<AccountBootstrapPublic>,
    pub acknowledged: bool,
    pub migration: Option<Migration>,
    pub network_digest: Option<String>,
}
pub struct Profile {
    pub home: PathBuf,
    pub header: Header,
    pub ownership: SetupOwnership,
    pub phrase: Option<zeroize::Zeroizing<String>>,
}
impl Profile {
    pub fn acquire(home: &Path) -> Result<Self> {
        let (home, ownership) = Setup::account_ownership(home)?;
        let file = home.join("setup.json");
        let header = if file.try_exists()? {
            let header: Header = serde_json::from_slice(&model::read(&file, 256 * 1024)?)?;
            Self::validate(&home, &header)?;
            header
        } else {
            // Refuse an unrelated directory; .onboarding.lock is our sole new object.
            ensure!(
                std::fs::read_dir(&home)?
                    .all(|e| e.is_ok_and(|e| e.file_name() == ".onboarding.lock")),
                "Account destination is not empty"
            );
            let local_id = artifact::id()?;
            let header = Header {
                version: 2,
                profile_mode: ACCOUNT_BOOTSTRAP_MODE.into(),
                workspace: home.join(format!("account-{local_id}")),
                local_id,
                public: None,
                acknowledged: false,
                migration: None,
                network_digest: None,
            };
            model::write(&file, &serde_json::to_vec_pretty(&header)?, false)?;
            header
        };
        Ok(Self {
            home,
            header,
            ownership,
            phrase: None,
        })
    }
    pub fn from_legacy(
        setup: Setup,
        network_hash: String,
        pair: PairRecord,
        generation: u64,
    ) -> Result<Self> {
        let public = AccountBootstrapPublic::from_pair(&setup.ready()?)?;
        ensure!(
            setup.record.acknowledged && setup.phrase.is_none(),
            "Legacy recovery not acknowledged"
        );
        pair.validate(&setup.home, &public)?;
        let header = Header {
            version: 2,
            profile_mode: ACCOUNT_BOOTSTRAP_MODE.into(),
            local_id: setup.record.local_id.clone(),
            workspace: setup.record.workspace.clone(),
            public: Some(public),
            acknowledged: true,
            migration: Some(Migration {
                operation: artifact::id()?,
                generation,
                old: setup.record.clone(),
                network_hash: network_hash.clone(),
                pair,
            }),
            network_digest: Some(network_hash),
        };
        Self::validate(&setup.home, &header)?;
        // Same retained file object; the v2 fence PRECEDES the DB conversion.
        let ownership = setup.retain_ownership();
        let home = setup.home.clone();
        model::write(
            &home.join("setup.json"),
            &serde_json::to_vec_pretty(&header)?,
            true,
        )?;
        drop(setup);
        Ok(Self {
            home,
            header,
            ownership,
            phrase: None,
        })
    }
    fn validate(home: &Path, h: &Header) -> Result<()> {
        ensure!(
            h.version == 2 && h.profile_mode == ACCOUNT_BOOTSTRAP_MODE,
            "Unsupported account header"
        );
        artifact::canonical_id(&h.local_id)?;
        ensure!(
            h.workspace == home.join(format!("account-{}", h.local_id)),
            "Account workspace"
        );
        if let Some(info) = &h.public {
            info.validate()?;
            ensure!(info.workspace_dir == h.workspace, "Account public binding");
        }
        ensure!(
            !h.acknowledged || h.public.is_some(),
            "Account acknowledgement without receipt"
        );
        if let Some(digest) = &h.network_digest {
            artifact::canonical_id(digest)?;
        }
        if let Some(m) = &h.migration {
            artifact::canonical_id(&m.operation)?;
            artifact::canonical_id(&m.network_hash)?;
            let info = h.public.as_ref().context("Migration public")?;
            m.pair.validate(home, info)?;
            ensure!(
                m.old == m.pair.record && m.old.local_id == h.local_id,
                "Migration exact old record"
            );
        }
        Ok(())
    }
    pub fn persist(&mut self, next: Header) -> Result<()> {
        ensure!(
            serde_json::to_value(&self.header)?
                == serde_json::from_slice::<serde_json::Value>(&model::read(
                    &self.home.join("setup.json"),
                    256 * 1024
                )?)?,
            "Account header changed"
        );
        Self::validate(&self.home, &next)?;
        model::write(
            &self.home.join("setup.json"),
            &serde_json::to_vec_pretty(&next)?,
            true,
        )?;
        self.header = next;
        Ok(())
    }
    pub fn accept(&mut self, mut output: AccountBootstrapOutput) -> Result<()> {
        ensure!(
            self.header.public.is_none()
                && !self.header.acknowledged
                && output.public().workspace_dir == self.header.workspace
                && output.public().claim == self.header.local_id,
            "Account creation result binding"
        );
        verify_receipt(output.public())?;
        let mut next = self.header.clone();
        next.public = Some(output.public().clone());
        self.persist(next)?;
        self.phrase = Some(output.take_recovery_phrase());
        Ok(())
    }
    pub fn reconcile_created(&mut self) -> Result<()> {
        ensure!(
            self.header.public.is_none()
                && !self.header.acknowledged
                && self.header.migration.is_none(),
            "Creation reconciliation phase"
        );
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Receipt {
            version: u8,
            profile_mode: String,
            status: String,
            public: AccountBootstrapPublic,
            recovery_scope: String,
        }
        let receipt: Receipt = serde_json::from_slice(&model::read(
            &self.header.workspace.join("bootstrap-ready.json"),
            64 * 1024,
        )?)?;
        ensure!(
            receipt.version == 1
                && receipt.profile_mode == ACCOUNT_BOOTSTRAP_MODE
                && receipt.status == "ready-account8"
                && receipt.recovery_scope == ORDERED2_RECOVERY_SCOPE
                && receipt.public.workspace_dir == self.header.workspace
                && receipt.public.claim == self.header.local_id,
            "Creation receipt does not match the retained intent"
        );
        verify_receipt(&receipt.public)?;
        let mut next = self.header.clone();
        next.public = Some(receipt.public);
        self.persist(next)
    }
    pub fn ready(&self) -> Result<AccountBootstrapPublic> {
        let info = self
            .header
            .public
            .clone()
            .context("Account creation incomplete")?;
        if self.header.migration.is_none() {
            verify_receipt(&info)?;
        } else {
            verify_identity(&info)?;
        }
        Ok(info)
    }
    pub fn acknowledge(&mut self) -> Result<()> {
        let _ = self.ready()?;
        let mut h = self.header.clone();
        h.acknowledged = true;
        self.persist(h)?;
        self.phrase = None;
        Ok(())
    }
    pub fn finish_migration(&mut self) -> Result<()> {
        ensure!(self.header.migration.is_some(), "No conversion to finish");
        let mut h = self.header.clone();
        h.migration = None;
        self.persist(h)
    }
    pub fn pin_network(&mut self, digest: String) -> Result<()> {
        artifact::canonical_id(&digest)?;
        ensure!(
            self.header.public.is_some()
                && self.header.acknowledged
                && self
                    .header
                    .network_digest
                    .as_ref()
                    .is_none_or(|old| old == &digest),
            "Account network identity changed"
        );
        if self.header.network_digest.is_none() {
            let mut next = self.header.clone();
            next.network_digest = Some(digest);
            self.persist(next)?;
        }
        Ok(())
    }
}
pub fn verify_identity(info: &AccountBootstrapPublic) -> Result<()> {
    info.validate()?;
    let c = kilogram_protocol::ordered_dialog_v2::ParsedCredentialBundle::parse(&model::read(
        &info.credential_file,
        16 * 1024,
    )?)?
    .verify_root()?;
    ensure!(
        c.certificate().account_id() == info.account_id
            && c.certificate().device_id() == info.device_id
            && model::read(&info.certificate_file, 16 * 1024)? == c.certificate().encode()?
            && model::read(&info.authority_file, 16 * 1024)? == c.authority().encode()?,
        "Account credential binding"
    );
    let list = kilogram_identity::AccountDeviceListSnapshot::decode_and_verify(&model::read(
        &info.device_list_file,
        64 * 1024,
    )?)?;
    ensure!(
        list.account_id() == info.account_id
            && list.authority_snapshot().encode()? == c.authority().encode()?
            && list.certificate_for(info.device_id) == Some(c.certificate()),
        "Account device list"
    );
    Ok(())
}
pub fn public_path(home: &Path, info: &AccountBootstrapPublic, path: &Path) -> Result<()> {
    crate::connection::validate_public_path(home, &info.state_dir, &info.account_root_dir, path)
}
pub fn verify_receipt(info: &AccountBootstrapPublic) -> Result<()> {
    verify_identity(info)?;
    let ready: serde_json::Value =
        serde_json::from_slice(&model::read(&info.receipt_file, 64 * 1024)?)?;
    let candidate: serde_json::Value = serde_json::from_slice(&model::read(
        &info.workspace_dir.join("bootstrap-candidate.json"),
        64 * 1024,
    )?)?;
    // Converted v1 keeps its exact original public receipt/keys; its header and
    // actual RuntimeContacts layout, rather than a rewritten receipt, fence it.
    for (r, status) in [
        (&ready, "ready-account8"),
        (&candidate, "candidate-validated-before-commit"),
    ] {
        let mode = r["profile_mode"].as_str().context("Receipt mode")?;
        ensure!(
            r["version"] == 1 && r["recovery_scope"] == ORDERED2_RECOVERY_SCOPE,
            "Account receipt version"
        );
        if mode == ACCOUNT_BOOTSTRAP_MODE {
            ensure!(
                r["status"] == status && r["public"] == serde_json::to_value(info)?,
                "Account receipt binding"
            );
        } else {
            ensure!(
                mode == kilogram_bootstrap_contract::ORDERED2_BOOTSTRAP_MODE,
                "Receipt profile mode"
            );
            let old: Ordered2BootstrapPublic = serde_json::from_value(r["public"].clone())?;
            ensure!(
                AccountBootstrapPublic::from_pair(&old)? == *info
                    && r["status"]
                        == if std::ptr::eq(r, &ready) {
                            "ready-runtime6"
                        } else {
                            "candidate-validated-before-commit"
                        },
                "Legacy receipt binding"
            );
        }
    }
    Ok(())
}
