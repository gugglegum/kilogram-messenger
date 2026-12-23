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
pub use messaging::{AccountMessenger, ScopedDirectContact};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composer: Option<crate::composer::Descriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<AttachmentHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub groups: Option<GroupHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_files: Option<GroupHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<GroupHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revisions: Option<GroupHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scoped_identity: Option<GroupHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<GroupHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replies: Option<GroupHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactions: Option<GroupHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forwarding: Option<GroupHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notifications: Option<GroupHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_continuity: Option<GroupHeader>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentHeader {
    pub source_generation: u64,
    pub source_digest: String,
    pub token: String,
    pub ready: bool,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupHeader {
    pub source_generation: u64,
    pub source_digest: String,
    pub token: String,
    pub ready: bool,
}
pub struct Profile {
    pub home: PathBuf,
    pub header: Header,
    pub ownership: SetupOwnership,
    pub phrase: Option<zeroize::Zeroizing<String>>,
    recovery: bool,
}
impl Profile {
    pub fn supports_header_version(version: u64) -> bool {
        (2..=15).contains(&version)
    }

    pub fn acquire(home: &Path) -> Result<Self> {
        let (home, ownership) = Setup::account_ownership(home)?;
        let file = home.join("setup.json");
        let header = if file.try_exists()? {
            let raw = model::read(&file, 256 * 1024)?;
            let shape: serde_json::Value = serde_json::from_slice(&raw)?;
            ensure!(
                !(shape["version"] == 2
                    && shape
                        .as_object()
                        .is_some_and(|o| o.contains_key("composer"))),
                "Inactive composer field in v2 header"
            );
            let header: Header = serde_json::from_slice(&raw)?;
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
                composer: None,
                attachments: None,
                groups: None,
                group_files: None,
                channels: None,
                revisions: None,
                scoped_identity: None,
                reading: None,
                replies: None,
                reactions: None,
                forwarding: None,
                notifications: None,
                recovery_continuity: None,
            };
            model::write(&file, &serde_json::to_vec_pretty(&header)?, false)?;
            header
        };
        Ok(Self {
            home,
            header,
            ownership,
            phrase: None,
            recovery: false,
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
            composer: None,
            attachments: None,
            groups: None,
            group_files: None,
            channels: None,
            revisions: None,
            scoped_identity: None,
            reading: None,
            replies: None,
            reactions: None,
            forwarding: None,
            notifications: None,
            recovery_continuity: None,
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
            recovery: false,
        })
    }

    /// The caller has already checked the protected recovery attempt and
    /// reserved this exact destination. Ordinary writers never read this
    /// private header.
    pub fn recovered(ownership: SetupOwnership, info: AccountBootstrapPublic) -> Result<Self> {
        let home = info.workspace_dir.parent().context("Recovered workspace parent")?.to_owned();
        ensure!(ownership.owns_profile(&home), "Recovered profile/lease mismatch");
        verify_receipt(&info)?;
        let file = home.join("recovery-pending.json");
        let header = if file.try_exists()? {
            let saved: Header = serde_json::from_slice(&model::read(&file, 256 * 1024)?)?;
            ensure!(saved.public.as_ref() == Some(&info) && saved.acknowledged
                && saved.migration.is_none() && saved.network_digest.is_none(), "Recovery header changed");
            saved
        } else {
            ensure!(!home.join("setup.json").try_exists()?, "Ordinary profile already exists");
            let header = Header {
                version: 2,
                profile_mode: ACCOUNT_BOOTSTRAP_MODE.into(),
                local_id: info.claim.clone(),
                workspace: info.workspace_dir.clone(),
                public: Some(info),
                acknowledged: true,
                migration: None,
                network_digest: None,
                composer: None,
                attachments: None,
                groups: None,
                group_files: None,
                channels: None,
                revisions: None,
                scoped_identity: None,
                reading: None,
                replies: None,
                reactions: None,
                forwarding: None,
                notifications: None,
                recovery_continuity: None,
            };
            Self::validate(&home, &header)?;
            model::write(&file, &serde_json::to_vec_pretty(&header)?, false)?;
            header
        };
        Self::validate(&home, &header)?;
        Ok(Self { home, header, ownership, phrase: None, recovery: true })
    }

    pub fn recovered_header_bytes(&self) -> Result<Vec<u8>> {
        ensure!(self.recovery && self.ownership.owns_profile(&self.home)
            && matches!(self.header.version, 14 | 15)
            && self.header.notifications.as_ref().is_some_and(|h| h.ready)
            && self.header.recovery_continuity.as_ref().is_none_or(|h| h.ready),
            "Recovery initialization incomplete");
        Self::validate(&self.home, &self.header)?;
        Ok(serde_json::to_vec_pretty(&self.header)?)
    }

    pub fn publish_recovered(&self, expected: &[u8]) -> Result<()> {
        ensure!(self.recovered_header_bytes()? == expected, "Recovery header binding changed");
        let file = self.home.join("setup.json");
        let result = if file.try_exists()? { Ok(()) } else { model::write(&file, expected, false) };
        if model::read(&file, 256 * 1024).is_ok_and(|actual| actual == expected) {
            return Ok(());
        }
        result?;
        anyhow::bail!("Recovery publication unconfirmed")
    }

    fn validate(home: &Path, h: &Header) -> Result<()> {
        ensure!(
            Self::supports_header_version(u64::from(h.version)) && h.profile_mode == ACCOUNT_BOOTSTRAP_MODE,
            "Unsupported account header"
        );
        ensure!(
            (h.version >= 3) == h.composer.is_some(),
            "Account composer version fence"
        );
        if let Some(d) = &h.composer {
            d.validate()?;
        }
        ensure!((h.version >= 4) == h.attachments.is_some(), "Account attachment version fence");
        if let Some(attachments) = &h.attachments {
            artifact::canonical_id(&attachments.source_digest)?;
            artifact::canonical_id(&attachments.token)?;
            ensure!(attachments.source_generation > 0 && h.composer.as_ref().is_some_and(|d| d.ready), "Attachment predecessor");
        }
        ensure!((h.version >= 5) == h.groups.is_some(), "Account groups version fence");
        if let Some(groups) = &h.groups {
            artifact::canonical_id(&groups.source_digest)?;
            artifact::canonical_id(&groups.token)?;
            ensure!(groups.source_generation > 0 && h.attachments.as_ref().is_some_and(|a| a.ready), "Groups predecessor");
        }
        ensure!((h.version >= 6) == h.group_files.is_some(), "Account group files version fence");
        if let Some(files) = &h.group_files {
            artifact::canonical_id(&files.source_digest)?;
            artifact::canonical_id(&files.token)?;
            ensure!(
                h.groups.as_ref().is_some_and(|group| group.ready && group.source_generation < files.source_generation),
                "Group files predecessor"
            );
        }
        ensure!((h.version >= 7) == h.channels.is_some(), "Account channels version fence");
        if let Some(channels) = &h.channels {
            artifact::canonical_id(&channels.source_digest)?;
            artifact::canonical_id(&channels.token)?;
            ensure!(
                h.group_files.as_ref().is_some_and(|files| {
                    files.ready && files.source_generation < channels.source_generation
                }),
                "Channels predecessor"
            );
        }
        ensure!((h.version >= 8) == h.revisions.is_some(), "Account revisions version fence");
        if let Some(revisions) = &h.revisions {
            artifact::canonical_id(&revisions.source_digest)?;
            artifact::canonical_id(&revisions.token)?;
            ensure!(
                h.channels.as_ref().is_some_and(|channels| {
                    channels.ready && channels.source_generation < revisions.source_generation
                }),
                "Message revisions predecessor"
            );
        }
        ensure!((h.version >= 9) == h.scoped_identity.is_some(), "Account scoped identity version fence");
        if let Some(scoped) = &h.scoped_identity {
            artifact::canonical_id(&scoped.source_digest)?;
            artifact::canonical_id(&scoped.token)?;
            ensure!(
                h.revisions.as_ref().is_some_and(|revisions| {
                    revisions.ready && revisions.source_generation < scoped.source_generation
                }),
                "Scoped identity predecessor"
            );
        }
        ensure!((h.version >= 10) == h.reading.is_some(), "Account reading version fence");
        if let Some(reading) = &h.reading {
            artifact::canonical_id(&reading.source_digest)?;
            artifact::canonical_id(&reading.token)?;
            ensure!(h.scoped_identity.as_ref().is_some_and(|scoped| {
                scoped.ready && scoped.source_generation < reading.source_generation
            }), "Reading initialization predecessor");
        }
        ensure!((h.version >= 11) == h.replies.is_some(), "Account replies version fence");
        if let Some(replies) = &h.replies {
            artifact::canonical_id(&replies.source_digest)?;
            artifact::canonical_id(&replies.token)?;
            ensure!(h.reading.as_ref().is_some_and(|reading| {
                reading.ready && reading.source_generation < replies.source_generation
            }), "Replies initialization predecessor");
        }
        ensure!((h.version >= 12) == h.reactions.is_some(), "Account reactions version fence");
        if let Some(reactions) = &h.reactions {
            artifact::canonical_id(&reactions.source_digest)?;
            artifact::canonical_id(&reactions.token)?;
            ensure!(h.replies.as_ref().is_some_and(|replies| {
                replies.ready && replies.source_generation < reactions.source_generation
            }), "Reactions initialization predecessor");
        }
        ensure!((h.version >= 13) == h.forwarding.is_some(), "Account forwarding version fence");
        if let Some(forwarding) = &h.forwarding {
            artifact::canonical_id(&forwarding.source_digest)?;
            artifact::canonical_id(&forwarding.token)?;
            ensure!(h.reactions.as_ref().is_some_and(|reactions| {
                reactions.ready && reactions.source_generation < forwarding.source_generation
            }), "Forwarding initialization predecessor");
        }
        ensure!((h.version >= 14) == h.notifications.is_some(), "Account notifications version fence");
        if let Some(notifications) = &h.notifications {
            artifact::canonical_id(&notifications.source_digest)?;
            artifact::canonical_id(&notifications.token)?;
            ensure!(h.forwarding.as_ref().is_some_and(|forwarding| {
                forwarding.ready && forwarding.source_generation < notifications.source_generation
            }), "Notifications initialization predecessor");
        }
        ensure!((h.version >= 15) == h.recovery_continuity.is_some(), "Account recovery continuity version fence");
        if let Some(recovery) = &h.recovery_continuity {
            artifact::canonical_id(&recovery.source_digest)?;
            artifact::canonical_id(&recovery.token)?;
            ensure!(h.notifications.as_ref().is_some_and(|notifications| {
                notifications.ready && notifications.source_generation < recovery.source_generation
            }), "Recovery continuity initialization predecessor");
        }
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

    pub fn read_header(home: &Path) -> Result<Header> {
        let header = serde_json::from_slice(&model::read(&home.join("setup.json"), 256 * 1024)?)?;
        Self::validate(home, &header)?;
        Ok(header)
    }

    pub fn begin_attachments(&mut self, source_generation: u64, source_digest: String) -> Result<AttachmentHeader> {
        ensure!(self.header.version == 3, "Attachment initialization predecessor");
        let attachment = AttachmentHeader { source_generation, source_digest, token: artifact::id()?, ready: false };
        let mut next = self.header.clone();
        next.version = 4;
        next.attachments = Some(attachment.clone());
        self.persist(next)?;
        Ok(attachment)
    }

    pub fn finish_attachments(&mut self, pending: &AttachmentHeader) -> Result<()> {
        ensure!(!pending.ready && self.header.attachments.as_ref() == Some(pending), "Attachment initialization changed");
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.attachments = Some(ready);
        self.persist(next)
    }
    pub fn begin_groups(&mut self, source_generation: u64, source_digest: String) -> Result<GroupHeader> {
        ensure!(self.header.version == 4 && self.header.attachments.as_ref().is_some_and(|a| a.ready), "Groups initialization predecessor");
        let groups = GroupHeader { source_generation, source_digest, token: artifact::id()?, ready: false };
        let mut next = self.header.clone();
        next.version = 5;
        next.groups = Some(groups.clone());
        self.persist(next)?;
        Ok(groups)
    }

    pub fn finish_groups(&mut self, pending: &GroupHeader) -> Result<()> {
        ensure!(!pending.ready && self.header.groups.as_ref() == Some(pending), "Groups initialization changed");
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.groups = Some(ready);
        self.persist(next)
    }

    pub fn begin_group_files(&mut self, source_generation: u64, source_digest: String) -> Result<GroupHeader> {
        ensure!(self.header.version == 5 && self.header.groups.as_ref().is_some_and(|a| a.ready), "Group files initialization predecessor");
        let files = GroupHeader { source_generation, source_digest, token: artifact::id()?, ready: false };
        let mut next = self.header.clone();
        next.version = 6;
        next.group_files = Some(files.clone());
        self.persist(next)?;
        Ok(files)
    }

    pub fn finish_group_files(&mut self, pending: &GroupHeader) -> Result<()> {
        ensure!(!pending.ready && self.header.group_files.as_ref() == Some(pending), "Group files initialization changed");
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.group_files = Some(ready);
        self.persist(next)
    }

    pub fn begin_channels(&mut self, source_generation: u64, source_digest: String) -> Result<GroupHeader> {
        ensure!(
            self.header.version == 6 && self.header.group_files.as_ref().is_some_and(|files| files.ready),
            "Channel initialization predecessor"
        );
        let pending = GroupHeader {
            source_generation,
            source_digest,
            token: artifact::id()?,
            ready: false,
        };
        let mut next = self.header.clone();
        next.version = 7;
        next.channels = Some(pending.clone());
        self.persist(next)?;
        Ok(pending)
    }

    pub fn finish_channels(&mut self, pending: &GroupHeader) -> Result<()> {
        ensure!(
            !pending.ready && self.header.channels.as_ref() == Some(pending),
            "Channel initialization changed"
        );
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.channels = Some(ready);
        self.persist(next)
    }

    pub fn begin_revisions(&mut self, source_generation: u64, source_digest: String) -> Result<GroupHeader> {
        ensure!(
            self.header.version == 7 && self.header.channels.as_ref().is_some_and(|channels| channels.ready),
            "Message revisions predecessor"
        );
        let pending = GroupHeader { source_generation, source_digest, token: artifact::id()?, ready: false };
        let mut next = self.header.clone();
        next.version = 8;
        next.revisions = Some(pending.clone());
        self.persist(next)?;
        Ok(pending)
    }

    pub fn finish_revisions(&mut self, pending: &GroupHeader) -> Result<()> {
        ensure!(!pending.ready && self.header.revisions.as_ref() == Some(pending),
            "Message revisions initialization changed");
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.revisions = Some(ready);
        self.persist(next)
    }

    pub fn begin_scoped_identity(&mut self, source_generation: u64, source_digest: String) -> Result<GroupHeader> {
        ensure!(
            self.header.version == 8 && self.header.revisions.as_ref().is_some_and(|revisions| revisions.ready),
            "Scoped identity predecessor"
        );
        let pending = GroupHeader { source_generation, source_digest, token: artifact::id()?, ready: false };
        let mut next = self.header.clone();
        next.version = 9;
        next.scoped_identity = Some(pending.clone());
        self.persist(next)?;
        Ok(pending)
    }

    pub fn finish_scoped_identity(&mut self, pending: &GroupHeader) -> Result<()> {
        ensure!(
            !pending.ready && self.header.scoped_identity.as_ref() == Some(pending),
            "Scoped identity initialization changed"
        );
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.scoped_identity = Some(ready);
        self.persist(next)
    }

    pub fn begin_reading(&mut self, source_generation: u64, source_digest: String) -> Result<GroupHeader> {
        ensure!(self.header.version == 9 && self.header.scoped_identity.as_ref().is_some_and(|scoped| scoped.ready),
            "Reading initialization predecessor");
        let pending = GroupHeader { source_generation, source_digest, token: artifact::id()?, ready: false };
        let mut next = self.header.clone();
        next.version = 10;
        next.reading = Some(pending.clone());
        self.persist(next)?;
        Ok(pending)
    }

    pub fn finish_reading(&mut self, pending: &GroupHeader) -> Result<()> {
        ensure!(!pending.ready && self.header.reading.as_ref() == Some(pending), "Reading initialization changed");
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.reading = Some(ready);
        self.persist(next)
    }

    pub fn begin_replies(&mut self, source_generation: u64, source_digest: String) -> Result<GroupHeader> {
        ensure!(self.header.version == 10 && self.header.reading.as_ref().is_some_and(|reading| reading.ready),
            "Replies initialization predecessor");
        let pending = GroupHeader { source_generation, source_digest, token: artifact::id()?, ready: false };
        let mut next = self.header.clone();
        next.version = 11;
        next.replies = Some(pending.clone());
        self.persist(next)?;
        Ok(pending)
    }

    pub fn finish_replies(&mut self, pending: &GroupHeader) -> Result<()> {
        ensure!(!pending.ready && self.header.replies.as_ref() == Some(pending), "Replies initialization changed");
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.replies = Some(ready);
        self.persist(next)
    }
    pub fn begin_reactions(&mut self, source_generation: u64, source_digest: String) -> Result<GroupHeader> {
        ensure!(self.header.version == 11 && self.header.replies.as_ref().is_some_and(|replies| replies.ready),
            "Reactions initialization predecessor");
        let pending = GroupHeader { source_generation, source_digest, token: artifact::id()?, ready: false };
        let mut next = self.header.clone();
        next.version = 12;
        next.reactions = Some(pending.clone());
        self.persist(next)?;
        Ok(pending)
    }

    pub fn finish_reactions(&mut self, pending: &GroupHeader) -> Result<()> {
        ensure!(!pending.ready && self.header.reactions.as_ref() == Some(pending), "Reactions initialization changed");
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.reactions = Some(ready);
        self.persist(next)
    }

    pub fn begin_forwarding(&mut self, source_generation: u64, source_digest: String) -> Result<GroupHeader> {
        ensure!(self.header.version == 12 && self.header.reactions.as_ref().is_some_and(|reactions| reactions.ready),
            "Forwarding initialization predecessor");
        let pending = GroupHeader { source_generation, source_digest, token: artifact::id()?, ready: false };
        let mut next = self.header.clone();
        next.version = 13;
        next.forwarding = Some(pending.clone());
        self.persist(next)?;
        Ok(pending)
    }

    pub fn finish_forwarding(&mut self, pending: &GroupHeader) -> Result<()> {
        ensure!(!pending.ready && self.header.forwarding.as_ref() == Some(pending), "Forwarding initialization changed");
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.forwarding = Some(ready);
        self.persist(next)
    }

    pub fn begin_notifications(&mut self, source_generation: u64, source_digest: String) -> Result<GroupHeader> {
        ensure!(self.header.version == 13 && self.header.forwarding.as_ref().is_some_and(|state| state.ready),
            "Notifications initialization predecessor");
        let pending = GroupHeader { source_generation, source_digest, token: artifact::id()?, ready: false };
        let mut next = self.header.clone();
        next.version = 14;
        next.notifications = Some(pending.clone());
        self.persist(next)?;
        Ok(pending)
    }

    pub fn finish_notifications(&mut self, pending: &GroupHeader) -> Result<()> {
        ensure!(!pending.ready && self.header.notifications.as_ref() == Some(pending), "Notifications initialization changed");
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.notifications = Some(ready);
        self.persist(next)
    }

    pub fn begin_recovery_continuity(&mut self, source_generation: u64, source_digest: String) -> Result<GroupHeader> {
        ensure!(self.header.version == 14 && self.header.notifications.as_ref().is_some_and(|state| state.ready),
            "Recovery continuity initialization predecessor");
        let pending = GroupHeader { source_generation, source_digest, token: artifact::id()?, ready: false };
        let mut next = self.header.clone();
        next.version = 15;
        next.recovery_continuity = Some(pending.clone());
        self.persist(next)?;
        Ok(pending)
    }

    pub fn finish_recovery_continuity(&mut self, pending: &GroupHeader) -> Result<()> {
        ensure!(!pending.ready && self.header.recovery_continuity.as_ref() == Some(pending), "Recovery continuity initialization changed");
        let mut next = self.header.clone();
        let mut ready = pending.clone();
        ready.ready = true;
        next.recovery_continuity = Some(ready);
        self.persist(next)
    }

    pub fn persist(&mut self, next: Header) -> Result<()> {
        let path = self.home.join(if self.recovery { "recovery-pending.json" } else { "setup.json" });
        ensure!(
            self.ownership.owns_profile(&self.home),
            "Account header/retained lease mismatch"
        );
        ensure!(
            serde_json::to_value(&self.header)?
                == serde_json::from_slice::<serde_json::Value>(&model::read(
                    &path,
                    256 * 1024
                )?)?,
            "Account header changed"
        );
        Self::validate(&self.home, &next)?;
        let publication = model::write(
            &path,
            &serde_json::to_vec_pretty(&next)?,
            true,
        );
        let actual = model::read(&path, 256 * 1024)
            .and_then(|b| Ok(serde_json::from_slice::<serde_json::Value>(&b)?));
        if actual
            .as_ref()
            .is_ok_and(|a| serde_json::to_value(&next).is_ok_and(|n| n == *a))
        {
            self.header = next;
            return Ok(());
        }
        publication?;
        anyhow::bail!("Account header publication unconfirmed; preserve profile")
    }
    pub fn prepare_composer(
        &mut self,
        incarnation: String,
        pairs: &[PairRecord],
    ) -> Result<(crate::composer::ProfileBinding, crate::composer::Descriptor)> {
        ensure!(
            self.ownership.owns_profile(&self.home),
            "Composer conversion/retained lease mismatch"
        );
        let info = self.ready()?;
        ensure!(pairs.len() <= 4, "Composer import capacity");
        for pair in pairs {
            pair.validate(&self.home, &info)?;
        }
        let binding = crate::composer::ProfileBinding {
            local_id: self.header.local_id.clone(),
            home: self.home.clone(),
            workspace: self.header.workspace.clone(),
            account: info.account_id.to_string(),
            device: info.device_id.to_string(),
            claim: info.claim.clone(),
            incarnation,
        };
        if let Some(descriptor) = self.header.composer.as_ref().filter(|d| d.ready) {
            return Ok((binding, descriptor.clone()));
        }
        let (sources, originals) = crate::composer::conversion_sources(pairs)?;
        let descriptor = if let Some(d) = &self.header.composer {
            ensure!(
                !d.ready && d.sources == sources,
                "Composer initialization sources changed; preserve profile"
            );
            d.clone()
        } else {
            let d = crate::composer::Descriptor {
                format: 1,
                epoch: crate::composer::token()?,
                ready: false,
                sources,
            };
            let mut next = self.header.clone();
            next.version = 3;
            next.composer = Some(d.clone());
            self.persist(next)?;
            d
        };
        crate::composer::initialize(binding.clone(), &descriptor, originals)?;
        let mut next = self.header.clone();
        let mut ready = descriptor;
        ready.ready = true;
        next.composer = Some(ready.clone());
        self.persist(next)?;
        Ok((binding, ready))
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
