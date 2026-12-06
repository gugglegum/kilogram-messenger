//! One DPAPI-protected intent under the existing Setup lock.
use super::model::{self, Setup};
use anyhow::{Context, Result, ensure};
use kilogram_runtime_ipc::ordered2::{Profile2Document, id};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, Metadata},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use zeroize::{Zeroize, Zeroizing};

const CAP: usize = 32 * 1024;
const FILE: &str = "intent.dpapi";
const STAGE_PREFIX: &str = "stage-";
const STAGE_SUFFIX: &str = ".dpapi.tmp";
const STAGE_RANDOM: usize = 12;
const TEXT_CAP: usize = kilogram_protocol::ordered_dialog_v2::MAX_TEXT;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    setup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invitation: Option<String>,
    account: String,
    device: String,
    claim: String,
    peer_account: String,
    peer_device: String,
    contexts: [String; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scoped: Option<ScopedBinding>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ScopedBinding {
    relationship: String,
    scope: String,
    incarnation: String,
    peer_certificate: String,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(super) enum Phase {
    Prepared,
    Accepted { queue_sequence: u64 },
    Conflict,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
enum Kind {
    #[serde(rename = "kilogram-cs3.3-send")]
    Send,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Intent {
    kind: Kind,
    pub(crate) version: u8,
    binding: Binding,
    pub(super) slot: u8,
    pub(super) context: [u8; 32],
    pub(super) request: [u8; 16],
    pub(super) phase: Phase,
    pub(super) text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) capture: Option<crate::composer::Capture>,
}
impl Drop for Intent {
    fn drop(&mut self) {
        self.text.zeroize();
        self.binding.claim.zeroize();
    }
}
// V1 remains a closed decoder: an account-only field, even null, must not
// silently expand the legacy accepted shape.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyIntent {
    kind: Kind,
    version: u8,
    binding: Binding,
    slot: u8,
    context: [u8; 32],
    request: [u8; 16],
    phase: Phase,
    text: String,
}
fn decode_legacy(raw: &[u8]) -> Result<Intent> {
    let i: LegacyIntent = serde_json::from_slice(raw)
        .map_err(|_| anyhow::anyhow!("Invalid legacy pending intent encoding"))?;
    ensure!(i.binding.scoped.is_none(), "Scoped binding in legacy pending intent");
    Ok(Intent {
        kind: i.kind,
        version: i.version,
        binding: i.binding,
        slot: i.slot,
        context: i.context,
        request: i.request,
        phase: i.phase,
        text: i.text,
        capture: None,
    })
}

pub(super) struct Store {
    home: PathBuf,
    pub(crate) binding: Binding,
    #[cfg(test)]
    fault: std::cell::Cell<Option<Mutation>>,
    #[cfg(test)]
    after_publish: Option<Box<dyn Fn() + Send>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mutation {
    Publish,
    Replace,
    #[cfg(test)]
    Remove,
}

impl Store {
    pub(super) fn new(setup: &Setup, profile: &Profile2Document) -> Result<Self> {
        let info = setup
            .record
            .public
            .as_ref()
            .context("Pending intent account")?;
        let peer = setup.record.peer.as_ref().context("Pending intent peer")?;
        info.validate()?;
        ensure!(
            profile.state_dir == info.state_dir
                && profile.state_dir == setup.record.workspace.join("device")
                && profile.account == info.account_id.to_string()
                && profile.device == info.device_id.to_string()
                && profile.claim == info.claim
                && profile.contexts == setup.record.contexts
                && profile.contexts == info.contexts
                && profile.enabled == [0, 1],
            "Pending intent profile binding"
        );
        for path in [&setup.home, &setup.record.workspace, &info.state_dir] {
            check_directory(path)?;
        }
        Ok(Self {
            home: setup.home.clone(),
            binding: Binding {
                setup: Some(setup.record.local_id.clone()),
                invitation: Some(setup.record.invitation.clone()),
                account: profile.account.clone(),
                device: profile.device.clone(),
                claim: profile.claim.clone(),
                peer_account: peer.account.to_string(),
                peer_device: peer.device.to_string(),
                contexts: profile.contexts.clone(),
                scoped: None,
            },
            #[cfg(test)]
            fault: std::cell::Cell::default(),
            #[cfg(test)]
            after_publish: None,
        })
    }

    pub(super) fn context(&self, slot: u8) -> Result<[u8; 32]> {
        id(self
            .binding
            .contexts
            .get(usize::from(slot))
            .context("Pending intent slot")?)
    }

    pub(super) fn load(&self) -> Result<Option<Intent>> {
        let dir = self.directory();
        check_directory(&self.home)?;
        if metadata(&dir)?.is_none() {
            return Ok(None);
        }
        check_directory(&dir)?;
        let final_path = dir.join(FILE);
        let mut staged = None;
        for entry in fs::read_dir(&dir)?.take(3) {
            let entry = entry?;
            let name = entry.file_name();
            if name == FILE {
                continue;
            }
            ensure!(
                staged.is_none() && name.to_str().is_some_and(stage_name),
                "Unexpected pending intent directory entry"
            );
            check_file(&entry.path())?.context("Missing staging file")?;
            staged = Some(entry.path());
        }
        let intent = if check_file(&final_path)?.is_some() {
            let protected = model::read(&final_path, CAP)?;
            let raw = Zeroizing::new(unprotect(&protected)?);
            ensure!(raw.len() <= CAP, "Pending intent plaintext cap");
            let intent = decode_legacy(&raw)?;
            ensure!(
                intent.version == 1
                    && intent.binding == self.binding
                    && self.context(intent.slot)? == intent.context
                    && intent.capture.is_none()
                    && valid_text(&intent.text),
                "Pending intent binding/shape"
            );
            Some(intent)
        } else {
            None
        };
        if let Some(staged) = staged {
            // Only the final name can authorize IPC. An interrupted temp write
            // never becomes an intent, even when its ciphertext is readable.
            fs::remove_file(staged)?;
        }
        Ok(intent)
    }

    pub(super) fn prepare(
        &self,
        slot: u8,
        request: [u8; 16],
        mut text: Zeroizing<String>,
    ) -> Result<Intent> {
        ensure!(slot < 2 && valid_text(&text), "Pending intent input");
        ensure!(self.load()?.is_none(), "A pending intent already exists");
        let intent = Intent {
            kind: Kind::Send,
            version: 1,
            binding: self.binding.clone(),
            slot,
            context: self.context(slot)?,
            request,
            phase: Phase::Prepared,
            text: std::mem::take(&mut *text),
            capture: None,
        };
        self.persist(&intent, Mutation::Publish)?;
        Ok(intent)
    }

    pub(super) fn transition(&self, intent: &mut Intent, phase: Phase) -> Result<()> {
        if intent.phase == phase {
            return Ok(());
        }
        ensure!(
            matches!(
                (intent.phase, phase),
                (Phase::Prepared, Phase::Accepted { .. })
                    | (Phase::Prepared | Phase::Accepted { .. }, Phase::Conflict)
            ),
            "Invalid pending intent transition"
        );
        ensure!(
            self.load()?.as_ref() == Some(intent),
            "Pending intent changed"
        );
        let previous = std::mem::replace(&mut intent.phase, phase);
        let result = self.persist(intent, Mutation::Replace);
        if result.is_err() {
            intent.phase = previous;
        }
        result
    }

    pub(super) fn remove_accepted(&self, intent: &Intent) -> Result<()> {
        ensure!(
            matches!(intent.phase, Phase::Accepted { .. }) && self.load()?.as_ref() == Some(intent),
            "Pending intent changed before cleanup"
        );
        #[cfg(test)]
        self.check_fault(Mutation::Remove)?;
        fs::remove_file(self.directory().join(FILE))?;
        Ok(())
    }

    fn directory(&self) -> PathBuf {
        self.home.join("pending-send")
    }

    fn persist(&self, intent: &Intent, mutation: Mutation) -> Result<()> {
        let raw = Zeroizing::new(
            serde_json::to_vec(intent).map_err(|_| anyhow::anyhow!("Encode pending intent"))?,
        );
        ensure!(raw.len() <= CAP, "Pending intent plaintext cap");
        let sealed = protect(&raw)?;
        ensure!(
            !sealed.is_empty() && sealed.len() <= CAP,
            "Pending intent ciphertext cap"
        );
        let dir = self.directory();
        if metadata(&dir)?.is_none() {
            fs::create_dir(&dir)?;
        }
        check_directory(&dir)?;
        let mut temp = tempfile::Builder::new()
            .prefix(STAGE_PREFIX)
            .suffix(STAGE_SUFFIX)
            .rand_bytes(STAGE_RANDOM)
            .tempfile_in(&dir)?;
        temp.write_all(&sealed)?;
        temp.as_file().sync_all()?;
        #[cfg(test)]
        self.check_fault(mutation)?;
        let path = dir.join(FILE);
        if mutation == Mutation::Publish {
            temp.persist_noclobber(path)?;
            #[cfg(test)]
            if let Some(after_publish) = &self.after_publish {
                after_publish();
            }
        } else {
            temp.persist(path)?;
        }
        ensure!(
            self.load()?.as_ref() == Some(intent),
            "Pending intent publication not confirmed"
        );
        Ok(())
    }

    #[cfg(test)]
    fn check_fault(&self, mutation: Mutation) -> Result<()> {
        if self.fault.get() == Some(mutation) {
            self.fault.set(None);
            anyhow::bail!("Injected pending intent storage failure");
        }
        Ok(())
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        self.binding.claim.zeroize();
    }
}

impl Binding {
    pub(crate) fn from_scoped(
        contact: &crate::account::ScopedDirectContact,
        profile: &kilogram_runtime_ipc::account3::Profile3Document,
    ) -> Result<Self> {
        for value in [
            &contact.relationship, &contact.scope, &contact.incarnation, &contact.contexts[0],
            &contact.contexts[1], &contact.peer_authority, &contact.peer_device, &contact.peer_certificate,
        ] {
            crate::artifact::canonical_id(value)?;
        }
        ensure!(contact.contexts[0] != contact.contexts[1], "Scoped original contexts");
        Ok(Self {
            setup: None, invitation: None,
            account: profile.public.account_id.to_string(), device: profile.public.device_id.to_string(),
            claim: profile.public.claim.clone(), peer_account: contact.peer_authority.clone(),
            peer_device: contact.peer_device.clone(), contexts: contact.contexts.clone(),
            scoped: Some(ScopedBinding {
                relationship: contact.relationship.clone(), scope: contact.scope.clone(),
                incarnation: contact.incarnation.clone(), peer_certificate: contact.peer_certificate.clone(),
            }),
        })
    }

    #[cfg(test)]
    pub(crate) fn composer_fixture(
        profile: &crate::composer::ProfileBinding,
        contexts: [String; 2],
    ) -> Self {
        Self {
            setup: Some("22".repeat(32)),
            invitation: Some("23".repeat(32)),
            account: profile.account.clone(),
            device: profile.device.clone(),
            claim: profile.claim.clone(),
            peer_account: "55".repeat(32),
            peer_device: "66".repeat(32),
            contexts,
            scoped: None,
        }
    }
    pub(crate) fn from_record(record: &model::Record) -> Result<Self> {
        let info = record.public.as_ref().context("Intent account missing")?;
        let peer = record.peer.as_ref().context("Intent peer missing")?;
        info.validate()?;
        peer.validate()?;
        ensure!(info.contexts == record.contexts, "Intent record contexts");
        Ok(Self {
            setup: Some(record.local_id.clone()),
            invitation: Some(record.invitation.clone()),
            account: info.account_id.to_string(),
            device: info.device_id.to_string(),
            claim: info.claim.clone(),
            peer_account: peer.account.to_string(),
            peer_device: peer.device.to_string(),
            contexts: record.contexts.clone(),
            scoped: None,
        })
    }
    pub(crate) fn context(&self, slot: u8) -> Result<[u8; 32]> {
        id(self
            .contexts
            .get(usize::from(slot))
            .context("Intent context slot")?)
    }
}
impl Intent {
    pub(crate) fn account(
        binding: Binding,
        slot: u8,
        request: [u8; 16],
        text: String,
        capture: Option<crate::composer::Capture>,
    ) -> Result<Self> {
        ensure!(
            valid_text(&text) && request != [0; 16],
            "Original body/request"
        );
        Ok(Self {
            kind: Kind::Send,
            version: if binding.scoped.is_some() { 3 } else { 2 },
            context: binding.context(slot)?,
            binding,
            slot,
            request,
            phase: Phase::Prepared,
            text,
            capture,
        })
    }
    pub(crate) fn validate_account(
        &self,
        profile: &crate::composer::ProfileBinding,
        relationship: &str,
    ) -> Result<()> {
        ensure!(
            self.version == (if self.binding.scoped.is_some() { 3 } else { 2 })
                && valid_text(&self.text)
                && self.request != [0; 16]
                && self.binding.context(self.slot)? == self.context,
            "Account intent shape"
        );
        if let Phase::Accepted { queue_sequence } = self.phase {
            ensure!(queue_sequence > 0, "Original queue sequence");
        }
        for value in [
            &self.binding.peer_account,
            &self.binding.peer_device,
        ] {
            crate::artifact::canonical_id(value)?;
        }
        let expected = match &self.binding.scoped {
            Some(scope) => {
                ensure!(self.binding.setup.is_none() && self.binding.invitation.is_none(),
                    "Scoped original cannot carry a legacy setup");
                for id in [&scope.relationship, &scope.scope, &scope.incarnation, &scope.peer_certificate] {
                    crate::artifact::canonical_id(id)?;
                }
                scope.relationship.clone()
            }
            None => {
                crate::artifact::canonical_id(self.binding.setup.as_deref().context("Original setup")?)?;
                let invitation = self.binding.invitation.as_deref().context("Original invitation")?;
                crate::account::relationship(invitation, &self.binding.contexts)?
            }
        };
        ensure!(
            self.binding.account == profile.account
                && self.binding.device == profile.device
                && self.binding.claim == profile.claim
                && expected == relationship,
            "Account original binding"
        );
        if let Some(c) = &self.capture {
            ensure!(
                c.binding.account == profile.account
                    && c.binding.incarnation == profile.incarnation
                    && c.binding.relationship == relationship
                    && c.binding.context == crate::artifact::hex(&self.context)
                    && c.binding.peer_account == self.binding.peer_account
                    && c.binding.peer_device == self.binding.peer_device
                    && self.binding.scoped.as_ref().is_none_or(|scope| c.binding.peer_certificate == scope.peer_certificate),
                "Captured original context"
            );
        }
        Ok(())
    }
}
/// Import finals only. In particular, never call Store::load's old stage cleanup.
pub(crate) fn read_for_composer(
    record: &model::Record,
    path: &Path,
) -> Result<(Option<String>, Option<Intent>)> {
    let dir = path.parent().context("Legacy intent directory")?;
    if metadata(dir)?.is_none() {
        return Ok((None, None));
    }
    check_directory(dir)?;
    for entry in fs::read_dir(dir)?.take(2) {
        ensure!(
            entry?.file_name() == FILE,
            "Legacy staging/unknown entry; preserve conversion source"
        );
    }
    if check_file(path)?.is_none() {
        return Ok((None, None));
    }
    let binding = Binding::from_record(record)?;
    let sealed = model::read(path, CAP)?;
    let raw = Zeroizing::new(unprotect(&sealed)?);
    ensure!(raw.len() <= CAP, "Legacy intent bound");
    let intent = decode_legacy(&raw)?;
    ensure!(
        intent.version == 1
            && intent.binding == binding
            && intent.capture.is_none()
            && binding.context(intent.slot)? == intent.context
            && valid_text(&intent.text),
        "Legacy intent binding/shape"
    );
    Ok((
        Some(blake3::hash(&sealed).to_hex().to_string()),
        Some(intent),
    ))
}

pub(crate) enum IntentBackend {
    Legacy(Store),
    Account(crate::composer::AccountIntentView),
}
impl IntentBackend {
    pub fn clear_confirmed(&self, capture: &crate::composer::Capture, request: [u8; 16]) -> bool {
        match self {
            Self::Legacy(_) => false,
            Self::Account(s) => s.handle.snapshot().is_some_and(|snapshot| {
                snapshot.available
                    && snapshot.slot(&capture.binding.context).is_some_and(|slot| {
                        slot.binding.as_ref() == Some(&capture.binding)
                            && slot
                                .clear
                                .as_ref()
                                .is_some_and(|c| c.request == request && c.stamp == capture.stamp)
                    })
            }),
        }
    }
    pub fn context(&self, slot: u8) -> Result<[u8; 32]> {
        match self {
            Self::Legacy(s) => s.context(slot),
            Self::Account(s) => s.binding.context(slot),
        }
    }
    pub fn load(&self) -> Result<Option<Intent>> {
        match self {
            Self::Legacy(s) => s.load(),
            Self::Account(s) => {
                let saved = s.handle.load_intent(&s.relationship)?;
                ensure!(saved.as_ref().is_none_or(|intent| intent.binding == s.binding),
                    "Protected original belongs to a different contact context");
                Ok(saved)
            }
        }
    }
    pub fn prepare(
        &self,
        slot: u8,
        request: [u8; 16],
        text: Zeroizing<String>,
        capture: Option<crate::composer::Capture>,
    ) -> Result<Intent> {
        match self {
            Self::Legacy(s) => {
                ensure!(
                    capture.is_none(),
                    "Legacy backend cannot capture account drafts"
                );
                s.prepare(slot, request, text)
            }
            Self::Account(s) => s.handle.prepare(s, slot, request, text, capture),
        }
    }
    pub fn transition(&self, intent: &mut Intent, phase: Phase) -> Result<()> {
        match self {
            Self::Legacy(s) => s.transition(intent, phase),
            Self::Account(s) => s.handle.transition(&s.relationship, intent, phase),
        }
    }
    pub fn remove_accepted(&self, intent: &Intent) -> Result<()> {
        match self {
            Self::Legacy(s) => s.remove_accepted(intent),
            Self::Account(s) => s.handle.remove(&s.relationship, intent),
        }
    }

    pub fn retire_reply(&self, intent: &Intent) -> Result<()> {
        match self {
            Self::Legacy(_) => anyhow::bail!("Legacy journal cannot protect a reply"),
            Self::Account(s) => s.handle.retire_reply_original(&s.relationship, intent),
        }
    }
}

pub fn valid_text(text: &str) -> bool {
    !text.is_empty() && text.len() <= TEXT_CAP
}

fn stage_name(name: &str) -> bool {
    name.strip_prefix(STAGE_PREFIX)
        .and_then(|name| name.strip_suffix(STAGE_SUFFIX))
        .is_some_and(|token| {
            token.len() == STAGE_RANDOM && token.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(!meta.file_type().is_symlink(), "Pending intent symlink");
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    meta.file_attributes() & 0x400 == 0,
                    "Pending intent reparse point"
                );
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn check_directory(path: &Path) -> Result<()> {
    ensure!(
        metadata(path)?.is_some_and(|meta| meta.is_dir()) && fs::canonicalize(path)? == path,
        "Unexpected pending intent directory"
    );
    Ok(())
}

fn check_file(path: &Path) -> Result<Option<Metadata>> {
    let meta = metadata(path)?;
    ensure!(
        meta.as_ref()
            .is_none_or(|meta| meta.is_file() && meta.len() <= CAP as u64),
        "Expected bounded pending intent file"
    );
    Ok(meta)
}

#[cfg(windows)]
pub(crate) fn protect(raw: &[u8]) -> Result<Vec<u8>> {
    stellar_agent_windows_identity::dpapi_protect(raw)
        .map_err(|_| anyhow::anyhow!("Pending intent Windows protection unavailable"))
}
#[cfg(windows)]
pub(crate) fn unprotect(raw: &[u8]) -> Result<Vec<u8>> {
    stellar_agent_windows_identity::dpapi_unprotect(raw)
        .map_err(|_| anyhow::anyhow!("Pending intent Windows protection unavailable"))
}
#[cfg(not(windows))]
pub(crate) fn protect(_: &[u8]) -> Result<Vec<u8>> {
    anyhow::bail!("Pending intent requires Windows protection")
}
#[cfg(not(windows))]
pub(crate) fn unprotect(_: &[u8]) -> Result<Vec<u8>> {
    anyhow::bail!("Pending intent requires Windows protection")
}

#[cfg(all(test, windows))]
mod tests;
