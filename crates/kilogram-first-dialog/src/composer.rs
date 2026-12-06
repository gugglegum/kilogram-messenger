//! Account-owned local drafts and the existing protected original intents.
//! No runtime/DB/key owner or send authority is introduced here.
use crate::{account::PairRecord, artifact, model::SetupOwnership, send_intent};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use zeroize::Zeroize;

mod io;
mod revisions;
mod service;
pub use revisions::{EditAddress, EditSlot, EditTarget, OriginalRevision, RevisionResolution};
pub use service::{Edit, Handle, Service, Ticket};
#[cfg(all(test, windows))]
mod tests;

pub const UNBOUND: &str = "unbound";
const PLAIN_CAP: usize = 512 * 1024;
const FILE_CAP: usize = 576 * 1024;
const BODY_CAP: usize = kilogram_protocol::ordered_dialog_v2::MAX_TEXT;
const GROUP_BODY_CAP: usize = kilogram_protocol::groups_v1::MAX_TEXT;
const LEGACY_DIRECT_DRAFTS: usize = 8;
const SCOPED_DIRECT_DRAFTS: usize = 16;
const GROUP_DRAFT_LIMIT: usize = 4;

pub(crate) fn token() -> Result<[u8; 16]> {
    let mut id = [0; 16];
    getrandom::fill(&mut id).map_err(|_| anyhow::anyhow!("Composer randomness unavailable"))?;
    ensure!(id != [0; 16], "Composer random token");
    Ok(id)
}
fn canonical(value: &str) -> Result<()> {
    artifact::canonical_id(value)
}

/// Stable low-level DTO. UI selection capabilities/generations are not stored.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextBinding {
    pub account: String,
    pub incarnation: String,
    pub relationship: String,
    pub context: String,
    pub peer_account: String,
    pub peer_device: String,
    pub peer_certificate: String,
}
impl ContextBinding {
    /// The local draft follows the same authenticated scoped conversation across a device change.
    pub fn same_conversation(&self, other: &Self) -> bool {
        self.account == other.account
            && self.incarnation == other.incarnation
            && self.relationship == other.relationship
            && self.context == other.context
            && self.peer_account == other.peer_account
    }

    fn validate(&self) -> Result<()> {
        for id in [
            &self.account,
            &self.incarnation,
            &self.relationship,
            &self.context,
            &self.peer_account,
            &self.peer_device,
            &self.peer_certificate,
        ] {
            canonical(id)?;
            ensure!(*id != "00".repeat(32), "Zero composer identity");
        }
        ensure!(self.account != self.peer_account, "Composer self binding");
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stamp {
    pub store: [u8; 16],
    pub slot: [u8; 16],
    pub revision: u64,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    pub binding: ContextBinding,
    pub stamp: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<kilogram_protocol::replies_v1::CapturedTarget>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClearReceipt {
    pub request: [u8; 16],
    pub stamp: Stamp,
}
/// Text is intentionally neither Debug nor part of diagnostic serialization.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    pub binding: Option<ContextBinding>,
    pub stamp: Stamp,
    pub text: String,
    pub clear: Option<ClearReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<kilogram_protocol::replies_v1::CapturedTarget>,
}
impl Slot {
    pub fn key(&self) -> &str {
        self.binding
            .as_ref()
            .map_or(UNBOUND, |b| b.context.as_str())
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        self.text.zeroize();
    }
}

#[derive(Clone, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProfileBinding {
    pub local_id: String,
    pub home: PathBuf,
    pub workspace: PathBuf,
    pub account: String,
    pub device: String,
    pub claim: String,
    pub incarnation: String,
}
impl ProfileBinding {
    fn validate(&self) -> Result<()> {
        for id in [
            &self.local_id,
            &self.account,
            &self.device,
            &self.claim,
            &self.incarnation,
        ] {
            canonical(id)?;
            ensure!(*id != "00".repeat(32), "Zero composer profile identity");
        }
        for path in [&self.home, &self.workspace] {
            ensure!(
                path.is_absolute() && path.to_str().is_some_and(|p| p.len() <= 4096),
                "Composer path bound"
            );
        }
        ensure!(
            self.workspace == self.home.join(format!("account-{}", self.local_id)),
            "Composer workspace binding"
        );
        Ok(())
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub relationship: String,
    pub path: PathBuf,
    pub digest: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Descriptor {
    pub format: u8,
    pub epoch: [u8; 16],
    pub ready: bool,
    pub sources: Vec<Source>,
}
impl Descriptor {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.format == 1 && self.epoch != [0; 16] && self.sources.len() <= 4,
            "Composer descriptor"
        );
        let mut ids = std::collections::BTreeSet::new();
        for s in &self.sources {
            canonical(&s.relationship)?;
            ensure!(
                ids.insert(&s.relationship)
                    && s.path.is_absolute()
                    && s.path.to_str().is_some_and(|p| p.len() <= 4096),
                "Composer source binding"
            );
            if let Some(h) = &s.digest {
                canonical(h)?;
            }
        }
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    binding: ProfileBinding,
    epoch: [u8; 16],
    generation: u64,
    operation: [u8; 16],
    slots: BTreeMap<String, Slot>,
    originals: BTreeMap<String, send_intent::Intent>,
    sources: Vec<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    groups: Option<GroupDrafts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revisions: Option<revisions::RevisionDrafts>,
}

#[derive(Clone, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct GroupDrafts {
    version: u8,
    migration: String,
    slots: BTreeMap<String, GroupDraft>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupDraft {
    pub group: String,
    pub stamp: Stamp,
    pub text: String,
    pub pending: Option<GroupIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<kilogram_protocol::replies_v1::CapturedTarget>,
    #[serde(default)]
    accepted_revision: u64,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupIntent {
    pub stamp: Stamp,
    pub head: kilogram_protocol::groups_v1::Head,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_audience: Option<kilogram_protocol::channels_v1::Audience>,
    pub request: [u8; 16],
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<kilogram_protocol::replies_v1::CapturedTarget>,
}

impl Drop for GroupDraft {
    fn drop(&mut self) { self.text.zeroize(); }
}

impl Drop for GroupIntent {
    fn drop(&mut self) { self.text.zeroize(); }
}
impl Document {
    fn direct_draft_limit(&self) -> usize {
        if self.version == 2 { SCOPED_DIRECT_DRAFTS } else { LEGACY_DIRECT_DRAFTS }
    }

    fn validate(&self, binding: &ProfileBinding, descriptor: &Descriptor) -> Result<()> {
        binding.validate()?;
        descriptor.validate()?;
        ensure!(
            matches!(self.version, 1 | 2)
                && self.binding == *binding
                && self.epoch == descriptor.epoch
                && self.sources == descriptor.sources
                && self.generation > 0
                && self.operation != [0; 16],
            "Composer document binding"
        );
        ensure!(
            self.slots.len() <= self.direct_draft_limit() + 1
                && self.originals.len() <= 4 && self.slots.contains_key(UNBOUND),
            "Composer capacity"
        );
        for (key, s) in &self.slots {
            ensure!(
                key == s.key()
                    && s.stamp.store == self.epoch
                    && s.stamp.slot != [0; 16]
                    && s.text.len() <= BODY_CAP,
                "Composer slot shape"
            );
            ensure!(
                s.text.is_empty() || s.stamp.revision > 0,
                "Unversioned draft text"
            );
            if let Some(b) = &s.binding {
                b.validate()?;
                ensure!(
                    b.account == binding.account && b.incarnation == binding.incarnation,
                    "Composer slot owner"
                );
            }
            if let Some(c) = &s.clear {
                ensure!(
                    c.request != [0; 16]
                        && c.stamp.store == s.stamp.store
                        && c.stamp.slot == s.stamp.slot
                        && c.stamp.revision <= s.stamp.revision,
                    "Composer clear fence"
                );
            }
        }
        for (rel, i) in &self.originals {
            canonical(rel)?;
            i.validate_account(binding, rel)?;
            if let Some(c) = &i.capture {
                let slot = self
                    .slots
                    .get(&c.binding.context)
                    .context("Captured draft missing")?;
                ensure!(
                    slot.binding.as_ref() == Some(&c.binding)
                        && c.stamp.store == self.epoch
                        && c.stamp.slot == slot.stamp.slot
                        && c.stamp.revision <= slot.stamp.revision,
                    "Composer original stamp"
                );
            }
        }
        if let Some(groups) = &self.groups {
            canonical(&groups.migration)?;
            ensure!(groups.version == 1 && groups.slots.len() <= GROUP_DRAFT_LIMIT, "Group draft layout");
            for (key, slot) in &groups.slots {
                canonical(key)?;
                ensure!(*key == slot.group && slot.stamp.store == self.epoch
                    && slot.stamp.slot != [0; 16] && slot.stamp.revision > 0
                    && slot.text.len() <= GROUP_BODY_CAP
                    && slot.accepted_revision <= slot.stamp.revision, "Group draft scope");
                if let Some(intent) = &slot.pending {
                    ensure!(intent.stamp.store == self.epoch && intent.stamp.slot == slot.stamp.slot
                        && intent.stamp.revision <= slot.stamp.revision && intent.stamp.revision > 0
                        && intent.request != [0; 16] && intent.head.id != [0; 32]
                        && !intent.text.trim().is_empty() && intent.text.len() <= GROUP_BODY_CAP, "Group draft intent scope");
                }
            }
        }
        if let Some(revisions) = &self.revisions {
            revisions.validate(self.epoch, binding)?;
        }
        Ok(())
    }
}
#[derive(Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub available: bool,
    pub loading: bool,
    pub observation: u64,
    pub generation: u64,
    /// Conversation slots in the active protected layout, excluding the unbound slot.
    pub context_capacity: usize,
    pub(crate) original_relationships: Vec<String>,
    pub slots: Vec<Slot>,
    pub groups: Vec<GroupDraft>,
    pub revisions: Vec<EditSlot>,
    pub problem: Option<String>,
}
impl Snapshot {
    pub fn slot(&self, key: &str) -> Option<&Slot> {
        self.slots.iter().find(|s| s.key() == key)
    }
}

/// Validated conversion inputs. No legacy cleanup or messenger refresh occurs.
pub(crate) fn conversion_sources(
    pairs: &[PairRecord],
) -> Result<(Vec<Source>, BTreeMap<String, send_intent::Intent>)> {
    ensure!(pairs.len() <= 4, "Composer source capacity");
    let mut sources = Vec::new();
    let mut originals = BTreeMap::new();
    for pair in pairs {
        let path = pair.home.join("pending-send").join("intent.dpapi");
        let (digest, intent) = send_intent::read_for_composer(&pair.record, &path)?;
        sources.push(Source {
            relationship: pair.relationship.clone(),
            path,
            digest,
        });
        if let Some(mut i) = intent {
            i.version = 2;
            originals.insert(pair.relationship.clone(), i);
        }
    }
    sources.sort_by(|a, b| a.relationship.cmp(&b.relationship));
    Ok((sources, originals))
}
pub(crate) fn initialize(
    binding: ProfileBinding,
    descriptor: &Descriptor,
    originals: BTreeMap<String, send_intent::Intent>,
) -> Result<()> {
    let mut slots = BTreeMap::new();
    slots.insert(
        UNBOUND.into(),
        Slot {
            binding: None,
            stamp: Stamp {
                store: descriptor.epoch,
                slot: token()?,
                revision: 0,
            },
            text: String::new(),
            clear: None,
            reply: None,
        },
    );
    let doc = Document {
        version: 1,
        binding: binding.clone(),
        epoch: descriptor.epoch,
        generation: 1,
        operation: token()?,
        slots,
        originals,
        sources: descriptor.sources.clone(),
        groups: None,
        revisions: None,
    };
    io::initialize(&binding, descriptor, &doc)
}

/// One fixed relationship view of the shared account backing.
#[derive(Clone)]
pub(crate) struct AccountIntentView {
    pub handle: Handle,
    pub relationship: String,
    pub binding: send_intent::Binding,
}
impl AccountIntentView {
    pub(crate) fn idle_for_display(&self) -> bool {
        self.handle.idle_relationship(&self.relationship)
    }
}
