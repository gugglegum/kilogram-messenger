//! Account catalogue and closed local layout transitions. There is one DB,
//! one transaction engine and one key allocation across all relationships.
use super::*;
use serde::{Deserialize, Serialize};
#[cfg(test)]
#[path = "contacts_runtime_tests.rs"]
mod tests;
pub(super) const ACCOUNT_BYTES: usize = 512 * 1024;
const PAIR_BYTES: usize = 96 * 1024;

pub struct AccountCreationClaim {
    pub account: Id,
    pub claim: Id,
    pub signing_secret: Zeroizing<Id>,
    pub encryption_secret: Zeroizing<Id>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct RuntimeRelationship {
    pub relationship: Id,
    pub peer: Option<RuntimePeerPin>,
    pub policy_generation: u64,
    /// Application-owned public ceremony state, authenticated inside the DB.
    /// The closed owner validates its identity/contexts before this storage call.
    pub metadata: Vec<u8>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct RuntimeAccountProfile {
    pub version: u8,
    pub incarnation: Id,
    pub account: Id,
    pub claim: Id,
    pub enrollment: RuntimeEnrollment,
    pub policy_generation: u64,
    pub next_author_sequence: u64,
    pub wall_high_water: u64,
    pub directory: contacts::Directory,
    pub relationships: Vec<RuntimeRelationship>,
}
pub struct RuntimeAccountMaterial {
    pub profile: RuntimeAccountProfile,
    pub signing: Zeroizing<Id>,
    pub encryption: Zeroizing<Id>,
}
pub struct RuntimeDeviceMaterial {
    pub account: Id,
    pub incarnation: Id,
    pub enrollment: RuntimeEnrollment,
    pub wall_high_water: u64,
    pub contacts: bool,
    pub contexts: Vec<Id>,
    pub signing: Zeroizing<Id>,
    pub encryption: Zeroizing<Id>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AttachmentUpgrade {
    pub source_generation: u64,
    pub source_digest: Id,
    pub token: Id,
}

pub struct AttachmentLayout {
    pub generation: u64,
    pub digest: Id,
    pub upgrade: Option<AttachmentUpgrade>,
}

#[derive(Clone, Serialize)]
pub enum AccountOperation {
    /// Caller already owns the same profile/DB and has durably fenced v1 UI
    /// downgrade before requesting this sole conversion transaction.
    ConvertRuntime6 {
        relationship: contacts::Relationship,
        metadata: Vec<u8>,
    },
    Register {
        relationship: contacts::Relationship,
        metadata: Vec<u8>,
    },
    SaveRelationship {
        relationship: Id,
        expected_metadata: Id,
        metadata: Vec<u8>,
        transition: RelationshipTransition,
    },
    PinOwnAuthority {
        revision: u64,
        raw: Vec<u8>,
        expected_policy: u64,
    },
    InitializeAttachments(AttachmentUpgrade),
    Attachments(AttachmentChange),
    InitializeGroups(groups::GroupsUpgrade),
    Groups(Box<groups::Apply>),
    GroupArchive(groups::Archive),
    InitializeGroupFiles(groups::GroupsUpgrade),
    GroupFile(group_attachments::Change),
    GroupFileEvent {
        group: Box<groups::Apply>,
        file: group_attachments::Change,
    },
    InitializeChannels(groups::GroupsUpgrade),
    Channel {
        group: Box<groups::Apply>,
        channel: Box<groups::ChannelApply>,
        file: Option<group_attachments::Change>,
    },
    ChannelIntent {
        intent: kilogram_protocol::channels_v1::PublicationIntent,
        file: Option<group_attachments::Intent>,
        cancel: bool,
    },
    InitializeRevisions(groups::GroupsUpgrade),
}
#[derive(Clone, Serialize)]
pub enum RelationshipTransition {
    Keep,
    BindPeer(contacts::Peer),
    StartInstall,
    BeginRenewal,
    FinishRenewal{consents:[Id;2]},
    CancelPending,
    RetireFailed,
}
fn account_key() -> Result<Key> {
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Account,
        *blake3::hash(b"kg:runtime-contacts:account/v1\0").as_bytes(),
    )
}
impl RuntimeAccountProfile {
    fn check(&self, root: &Root) -> Result<()> {
        let directory = &root
            .contacts
            .as_ref()
            .ok_or(Error::UnsupportedRuntimeProfile)?
            .directory;
        self.enrollment.check()?;
        if self.version != 1
            || self.account != root.account
            || self.claim != root.claim
            || self.incarnation != root.incarnation
            || self.policy_generation == 0
            || self.directory != *directory
            || self.relationships.len() != directory.relationships.len()
        {
            return Err(Error::Integrity("account catalogue binding"));
        }
        for (pair, entry) in directory.relationships.iter().zip(&self.relationships) {
            if entry.relationship != pair.id
                || entry.metadata.len() > PAIR_BYTES
                || entry.policy_generation == 0
            {
                return Err(Error::Integrity("account pair metadata binding"));
            }
            match (&pair.peer, &entry.peer) {
                (Some(a), Some(b)) if a.account == b.account && a.certificate == b.certificate => {}
                (None, None) => {}
                (Some(_), None) if !pair.active => {}
                _ => return Err(Error::Integrity("account peer pin binding")),
            }
        }
        Ok(())
    }
    pub(super) fn projection(&self, c: u8) -> Result<RuntimeProfile> {
        let resolved = self.directory.context(c)?;
        let pair = usize::from(resolved.ordinal()) / 2;
        let relation = self
            .directory
            .relationships
            .get(pair)
            .ok_or(Error::OwnerMismatch)?;
        let entry = self
            .relationships
            .get(pair)
            .ok_or(Error::Integrity("account pair missing"))?;
        Ok(RuntimeProfile {
            version: 1,
            incarnation: self.incarnation,
            account: self.account,
            claim: self.claim,
            contexts: relation.contexts,
            enrollment: self.enrollment.clone(),
            peer: entry.peer.clone(),
            policy_generation: entry.policy_generation,
            next_author_sequence: self.next_author_sequence,
            wall_high_water: self.wall_high_water,
        })
    }
}
impl RuntimeRepository {
    pub fn attachment_layout(&mut self) -> Result<AttachmentLayout> {
        self.account_profile()?;
        let root = &self.store.root;
        let contacts = root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
        Ok(AttachmentLayout {
            generation: root.generation,
            digest: *blake3::hash(&root.encode()).as_bytes(),
            upgrade: contacts.attachment_upgrade.clone(),
        })
    }

    pub fn account_id(&self) -> Result<Id> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        Ok(self.store.root.account)
    }
    pub fn clock_high_water(&mut self) -> Result<u64> {
        if self.is_contacts() {
            Ok(self.account_profile()?.wall_high_water)
        } else {
            Ok(self.profile()?.wall_high_water)
        }
    }
    pub fn context_ids(&self) -> Result<Vec<Id>> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        (0..self.store.root.context_count())
            .map(|c| self.store.root.context_id(c as u8))
            .collect()
    }
    pub fn relationship_ready(&self, c: u8) -> Result<bool> {
        self.store.root.context_id(c)?;
        Ok(self.store.root.contacts.as_ref().is_none_or(|root| {
            root.directory
                .relationships
                .get(usize::from(c) / 2)
                .is_some_and(|r| r.active && !r.retired && !r.renewing)
        }))
    }
    pub fn profile_for_context(&mut self, c: u8) -> Result<RuntimeProfile> {
        self.store.root.context_id(c)?;
        if self.is_contacts() {
            self.account_profile()?.projection(c)
        } else {
            self.profile()
        }
    }
    pub fn device_material(&mut self) -> Result<RuntimeDeviceMaterial> {
        let (account, incarnation, enrollment, wall_high_water) = if self.is_contacts() {
            let p = self.account_profile()?;
            (p.account, p.incarnation, p.enrollment, p.wall_high_water)
        } else {
            let p = self.profile()?;
            (p.account, p.incarnation, p.enrollment, p.wall_high_water)
        };
        Ok(RuntimeDeviceMaterial {
            account,
            incarnation,
            enrollment,
            wall_high_water,
            contexts: self.context_ids()?,
            contacts: self.is_contacts(),
            signing: Zeroizing::new(*self.store.root.signing),
            encryption: Zeroizing::new(*self.store.root.encryption),
        })
    }
    pub fn create_account(
        lock: StateDirectoryLock,
        claim: AccountCreationClaim,
        enrollment: RuntimeEnrollment,
        config: Config,
    ) -> Result<Self> {
        enrollment.check()?;
        let store = IndexedDialogVault::create_inner(
            lock,
            CreationClaim {
                account: claim.account,
                claim: claim.claim,
                signing_secret: claim.signing_secret,
                encryption_secret: claim.encryption_secret,
                contexts: [[0; 32]; 2],
            },
            config,
            Some(enrollment),
            None,
            true,
        )?;
        let mut this = Self { store, config };
        this.account_profile()?;
        Ok(this)
    }
    pub fn is_contacts(&self) -> bool {
        self.store.root.layout.is_contacts()
    }
    pub fn account_profile(&mut self) -> Result<RuntimeAccountProfile> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        if !self.is_contacts() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let tx = self.store.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut w = Work::new(&nodes, &values, &self.store.crypto, self.store.root.clone());
        w.account_profile()
    }
    pub fn account_material(&mut self) -> Result<RuntimeAccountMaterial> {
        Ok(RuntimeAccountMaterial {
            profile: self.account_profile()?,
            signing: Zeroizing::new(*self.store.root.signing),
            encryption: Zeroizing::new(*self.store.root.encryption),
        })
    }
    pub fn resolve_context(
        &self,
        reference: contacts::ContextRef,
    ) -> Result<contacts::ResolvedContext> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        self.store
            .root
            .contacts
            .as_ref()
            .ok_or(Error::UnsupportedRuntimeProfile)?
            .directory
            .resolve(reference)
    }
    pub fn contact_snapshot(&mut self, reference: contacts::ContextRef) -> Result<RuntimeSnapshot> {
        let c = self.resolve_context(reference)?.ordinal();
        self.snapshot(c)
    }
    pub fn account_commit(
        &mut self,
        expected: u64,
        id: Id,
        operation: AccountOperation,
        gate: &mut dyn FnMut() -> Result<()>,
    ) -> Result<CommitReport> {
        let raw = Zeroizing::new(
            postcard::to_allocvec(&(expected, &operation))
                .map_err(|_| Error::Bound("account operation"))?,
        );
        let cap = if matches!(operation, AccountOperation::Groups(_) | AccountOperation::Channel { .. }) {
            groups::OPERATION_LIMIT
        } else {
            2 * PAIR_BYTES
        };
        if raw.len() > cap {
            return Err(Error::Bound("account operation"));
        }
        // Account AAD exists even before the first relationship. Legacy
        // conversion uses its original account domain, never a fake context.
        let digest = self
            .store
            .crypto
            .hash(63, b"runtime-contacts-operation/v1", &raw)?;
        self.store.commit_with_gate(
            expected,
            id,
            digest,
            CommitInput::Contacts(Box::new(operation)),
            raw.len() * 3 + 16 * 1024,
            Some(gate),
        )
    }
    pub(super) fn validate_profile(&mut self) -> Result<()> {
        if self.is_contacts() {
            self.account_profile().map(|_| ())
        } else {
            self.profile().map(|_| ())
        }
    }
}
impl IndexedDialogVault {
    pub(super) fn bootstrap_account(
        &self,
        tx: &redb::WriteTransaction,
        enrollment: RuntimeEnrollment,
    ) -> Result<Root> {
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut w = Work::new(&nodes, &values, &self.crypto, self.root.clone());
        let profile = RuntimeAccountProfile {
            version: 1,
            incarnation: self.root.incarnation,
            account: self.root.account,
            claim: self.root.claim,
            enrollment,
            policy_generation: 1,
            next_author_sequence: 0,
            wall_high_water: 0,
            directory: contacts::Directory::default(),
            relationships: vec![],
        };
        w.save_account(&profile)?;
        w.root.check()?;
        w.tree.seal_changes()?;
        let root = w.root;
        let changed_nodes = w.tree.changed;
        let changed_values = w.changed;
        drop(nodes);
        drop(values);
        {
            let mut table = tx.open_table(NODES).map_err(db)?;
            for (key, value) in changed_nodes {
                if let Some(value) = value {
                    table.insert(key.as_slice(), value.as_slice()).map_err(db)?;
                }
            }
        }
        {
            let mut table = tx.open_table(VALUES).map_err(db)?;
            for (key, value) in changed_values {
                if let Some(value) = value {
                    table.insert(key.as_slice(), value.as_slice()).map_err(db)?;
                }
            }
        }
        Ok(root)
    }
}
impl<
    'a,
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
> Work<'a, N, V>
{
    pub(super) fn account_profile(&mut self) -> Result<RuntimeAccountProfile> {
        let raw = self
            .get(account_key()?)?
            .ok_or(Error::Integrity("account catalogue missing"))?;
        let profile: RuntimeAccountProfile = runtime2::unpack(&raw, ACCOUNT_BYTES)?;
        profile.check(&self.root)?;
        Ok(profile)
    }
    fn save_account(&mut self, p: &RuntimeAccountProfile) -> Result<()> {
        p.check(&self.root)?;
        let raw = runtime2::packed(p, ACCOUNT_BYTES)?;
        self.put(
            account_key()?,
            &raw,
            (ACCOUNT_BYTES - raw.len()) as u64,
            false,
        )?;
        Ok(())
    }
    pub(super) fn runtime_projection(&mut self, c: u8) -> Result<RuntimeProfile> {
        self.account_profile()?.projection(c)
    }
    pub(super) fn save_projection(&mut self, p: &RuntimeProfile) -> Result<()> {
        let mut account = self.account_profile()?;
        if p.account != account.account
            || p.incarnation != account.incarnation
            || p.claim != account.claim
        {
            return Err(Error::OwnerMismatch);
        }
        let c = self
            .runtime_scope
            .ok_or(Error::Bound("runtime projection scope"))?;
        let pair = usize::from(c) / 2;
        let relation = account
            .directory
            .relationships
            .get_mut(pair)
            .ok_or(Error::OwnerMismatch)?;
        let entry = account
            .relationships
            .get_mut(pair)
            .ok_or(Error::OwnerMismatch)?;
        if p.contexts != relation.contexts
            || p.next_author_sequence < account.next_author_sequence
            || p.policy_generation < entry.policy_generation
            || p.wall_high_water < account.wall_high_water
        {
            return Err(Error::StaleGeneration);
        }
        if let Some(peer) = &p.peer {
            if relation.peer.as_ref().is_none_or(|old| {
                old.account != peer.account || old.certificate != peer.certificate
            }) {
                return Err(Error::Conflict);
            }
        }
        let shared_changed = account.enrollment.authority_revision
            != p.enrollment.authority_revision
            || account.enrollment.authority != p.enrollment.authority;
        if shared_changed {
            account.policy_generation = account
                .policy_generation
                .checked_add(1)
                .ok_or(Error::Bound("account policy generation"))?;
        }
        account.enrollment = p.enrollment.clone();
        account.next_author_sequence = p.next_author_sequence;
        account.wall_high_water = p.wall_high_water;
        entry.peer = p.peer.clone();
        entry.policy_generation = p.policy_generation;
        if relation.peer.is_some() && entry.peer.is_some() && !relation.renewing {
            let base = (pair * 2) as u8;
            if self.get(runtime2::key(base, b"spec")?)?.is_some()
                && self.get(runtime2::key(base + 1, b"spec")?)?.is_some()
            {
                relation.active = true;
            }
        }
        if shared_changed {
            for (index, entry) in account.relationships.iter_mut().enumerate() {
                if index != pair {
                    entry.policy_generation = entry
                        .policy_generation
                        .checked_add(1)
                        .ok_or(Error::Bound("account policy fanout"))?;
                }
            }
        }
        self.root
            .contacts
            .as_mut()
            .ok_or(Error::UnsupportedRuntimeProfile)?
            .directory = account.directory.clone();
        self.refresh_crypto()?;
        self.save_account(&account)
    }
    pub(super) fn set_runtime_scope(&mut self, op: &RuntimeOperation) -> Result<()> {
        if !self.root.layout.is_contacts() {
            return Ok(());
        }
        let c = match op {
            RuntimeOperation::InstallContext { context, .. } => *context,
            RuntimeOperation::PinAuthority { account, .. } => {
                let directory = &self
                    .root
                    .contacts
                    .as_ref()
                    .ok_or(Error::UnsupportedRuntimeProfile)?
                    .directory;
                let pair = directory
                    .relationships
                    .iter()
                    .position(|r| r.peer.as_ref().is_some_and(|p| p.account == *account))
                    .or_else(|| {
                        (*account == self.root.account && !directory.relationships.is_empty())
                            .then_some(0)
                    })
                    .ok_or(Error::OwnerMismatch)?;
                (pair * 2) as u8
            }
            other => {
                other
                    .context_fence()
                    .ok_or(Error::Bound("runtime projection operation"))?
                    .0
            }
        };
        self.root.context_id(c)?;
        self.runtime_scope = Some(c);
        Ok(())
    }
    pub(super) fn account_check(&mut self, op: &AccountOperation, retry: bool) -> Result<()> {
        if let AccountOperation::InitializeAttachments(upgrade) = op {
            self.account_profile()?;
            let contacts = self.root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
            return if self.root.layout == RootLayout::RuntimeContacts8
                && upgrade.source_generation == self.root.generation
                && upgrade.source_digest == *blake3::hash(&self.root.encode()).as_bytes()
                && upgrade.token != [0; 32]
                && !retry
                || self.root.layout == RootLayout::RuntimeAttachments9
                    && contacts.attachment_upgrade.as_ref() == Some(upgrade)
                    && retry
            {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        if retry {
            return Ok(());
        }
        match op {
            AccountOperation::InitializeAttachments(_) => Err(Error::Conflict),
            AccountOperation::InitializeGroups(upgrade) => {
                if self.root.layout != RootLayout::RuntimeAttachments9
                    || upgrade.source_generation != self.root.generation
                    || upgrade.source_digest != *blake3::hash(&self.root.encode()).as_bytes()
                    || upgrade.token == [0; 32]
                {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::InitializeGroupFiles(upgrade) => {
                if self.root.layout != RootLayout::RuntimeGroups10
                    || upgrade.source_generation != self.root.generation
                    || upgrade.source_digest != *blake3::hash(&self.root.encode()).as_bytes()
                    || upgrade.token == [0; 32]
                {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::InitializeChannels(upgrade) => {
                if self.root.layout != RootLayout::RuntimeGroupFiles11
                    || upgrade.source_generation != self.root.generation
                    || upgrade.source_digest != *blake3::hash(&self.root.encode()).as_bytes()
                    || upgrade.token == [0; 32]
                {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::InitializeRevisions(upgrade) => {
                if self.root.layout != RootLayout::RuntimeChannels12
                    || upgrade.source_generation != self.root.generation
                    || upgrade.source_digest != *blake3::hash(&self.root.encode()).as_bytes()
                    || upgrade.token == [0; 32]
                {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::Groups(operation) => {
                if operation.record.kind()? == kilogram_protocol::channels_v1::Kind::Channel {
                    return Err(Error::Conflict);
                }
                self.group_check(operation)
            }
            AccountOperation::Channel { group, channel, file } => {
                if let Some(file) = file {
                    let event = match file {
                        group_attachments::Change::Publish { event, .. }
                        | group_attachments::Change::Receive { event, .. } => event,
                        _ => return Err(Error::Conflict),
                    };
                    if !group.history.iter().any(|row| matches!(&row.event, groups::Application::File(_))
                        && row.event.id().ok().as_ref() == Some(event))
                    {
                        return Err(Error::Conflict);
                    }
                }
                self.group_check(group)?;
                self.check_channel_apply(group, channel)
            }
            AccountOperation::ChannelIntent { .. } => {
                if !self.root.layout.supports_channels() {
                    return Err(Error::UnsupportedRuntimeProfile);
                }
                Ok(())
            }
            AccountOperation::GroupFileEvent { group, file } => {
                let event = match file {
                    group_attachments::Change::Publish { event, .. }
                    | group_attachments::Change::Receive { event, .. } => event,
                    _ => return Err(Error::Conflict),
                };
                if !self.root.layout.supports_group_files()
                    || group.record.kind()? == kilogram_protocol::channels_v1::Kind::Channel
                    || !group.history.iter().any(|row| matches!(&row.event, groups::Application::File(_))
                        && row.event.id().ok().as_ref() == Some(event))
                {
                    return Err(Error::Conflict);
                }
                self.group_check(group)
            }
            AccountOperation::GroupFile(change) => {
                if matches!(change, group_attachments::Change::Receive { .. } | group_attachments::Change::Publish { .. }) {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::GroupArchive(operation) => self.group_archive_check(*operation),
            AccountOperation::Attachments(_) => {
                self.attachment_catalogue()?;
                Ok(())
            }
            AccountOperation::PinOwnAuthority {
                revision,
                raw,
                expected_policy,
            } => {
                let p = self.account_profile()?;
                if p.policy_generation != *expected_policy {
                    return Err(Error::StaleGeneration);
                }
                if raw.is_empty()
                    || raw.len() > 16 * 1024
                    || *revision < p.enrollment.authority_revision
                    || (*revision == p.enrollment.authority_revision
                        && *raw != p.enrollment.authority)
                {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::ConvertRuntime6 {
                relationship,
                metadata,
            } => {
                if self.root.layout.is_contacts() {
                    let p = self.account_profile()?;
                    return if p.directory.relationships.first() == Some(relationship)
                        && p.relationships
                            .first()
                            .is_some_and(|e| e.metadata == *metadata)
                    {
                        Ok(())
                    } else {
                        Err(Error::Conflict)
                    };
                }
                if self.root.layout != RootLayout::Runtime6
                    || relationship.contexts != self.root.contexts
                    || metadata.len() > PAIR_BYTES
                {
                    return Err(Error::UnsupportedRuntimeProfile);
                }
                let profile = self.runtime_profile()?;
                let directory = contacts::Directory {
                    relationships: vec![relationship.clone()],
                };
                directory.validate()?;
                match (&relationship.peer, &profile.peer) {
                    (Some(a), Some(b))
                        if a.account == b.account && a.certificate == b.certificate =>
                    {
                        Ok(())
                    }
                    (None, None) => Ok(()),
                    _ => Err(Error::Conflict),
                }
            }
            AccountOperation::Register {
                relationship,
                metadata,
            } => {
                if metadata.len() > PAIR_BYTES {
                    return Err(Error::Bound("pair metadata"));
                }
                let p = self.account_profile()?;
                if relationship.active || relationship.irreversible || relationship.retired || relationship.renewing {
                    return Err(Error::PolicyRejected("new relationship phase"));
                }
                if let Some((i, _)) = p
                    .directory
                    .relationships
                    .iter()
                    .enumerate()
                    .find(|(_, r)| r.id == relationship.id)
                {
                    return if p.directory.relationships[i] == *relationship
                        && p.relationships[i].metadata == *metadata
                    {
                        Ok(())
                    } else {
                        Err(Error::Conflict)
                    };
                }
                let mut next = p.directory;
                next.append(relationship.clone())
            }
            AccountOperation::SaveRelationship {
                relationship,
                expected_metadata,
                metadata,
                transition,
            } => {
                if metadata.len() > PAIR_BYTES {
                    return Err(Error::Bound("pair metadata"));
                }
                let p = self.account_profile()?;
                let entry = p
                    .relationships
                    .iter()
                    .find(|e| e.relationship == *relationship)
                    .ok_or(Error::OwnerMismatch)?;
                if *blake3::hash(&entry.metadata).as_bytes() != *expected_metadata {
                    return Err(Error::StaleGeneration);
                }
                let i = p
                    .directory
                    .relationships
                    .iter()
                    .position(|r| r.id == *relationship)
                    .ok_or(Error::OwnerMismatch)?;
                let r = &p.directory.relationships[i];
                match transition {
                    RelationshipTransition::Keep => Ok(()),
                    RelationshipTransition::BindPeer(peer) => {
                        if r.active
                            || r.irreversible
                            || r.retired
                            || r.peer.as_ref().is_some_and(|p| p != peer)
                        {
                            return Err(Error::Conflict);
                        }
                        let mut directory = p.directory.clone();
                        directory.relationships[i].peer = Some(peer.clone());
                        directory.validate()
                    }
                    RelationshipTransition::StartInstall
                        if r.peer.is_some() && !r.active && !r.retired && !r.renewing =>
                    {
                        Ok(())
                    }
                    RelationshipTransition::BeginRenewal if r.irreversible&&!r.retired&&(r.active||r.renewing)=>Ok(()),
                    RelationshipTransition::FinishRenewal{consents} if r.renewing&&!r.retired=>{
                        for (slot,expected) in consents.iter().enumerate(){
                            let raw=self.get(runtime2::key((i*2+slot) as u8,b"spec")?)?.ok_or(Error::Integrity("Renewal context missing"))?;
                            let spec:RuntimeContextSpec=runtime2::unpack(&raw,runtime2::SPEC_BYTES)?;
                            if blake3::hash(&spec.consent).as_bytes()!=expected{return Err(Error::Conflict);}
                        }Ok(())
                    }
                    RelationshipTransition::CancelPending
                        if !r.irreversible
                            && !r.active
                            && !r.retired
                            && i + 1 == p.directory.relationships.len()
                            && !(i == 0
                                && self
                                    .root
                                    .contacts
                                    .as_ref()
                                    .is_some_and(|r| r.legacy_origin)) =>
                    {
                        for c in i * 2..i * 2 + 2 {
                            let base = self.root.context_base(c)?;
                            if self.root.roots[base..base + 24]
                                .iter()
                                .any(|r| *r != Summary::default())
                            {
                                return Err(Error::Conflict);
                            }
                        }
                        Ok(())
                    }
                    RelationshipTransition::RetireFailed if r.irreversible && !r.active && !r.renewing => Ok(()),
                    _ => Err(Error::PolicyRejected("relationship lifecycle")),
                }
            }
        }
    }
    pub(super) fn account_apply(&mut self, op: AccountOperation) -> Result<()> {
        match op {
            AccountOperation::InitializeAttachments(upgrade) => {
                let contacts = self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?;
                contacts.attachment_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeAttachments9;
                self.initialize_attachment_catalogue()
            }
            AccountOperation::Attachments(change) => self.apply_attachment_change(change),
            AccountOperation::InitializeGroups(upgrade) => self.group_initialize(upgrade),
            AccountOperation::InitializeGroupFiles(upgrade) => {
                self.preserve_legacy_group_originals()?;
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?
                    .group_file_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeGroupFiles11;
                Ok(())
            }
            AccountOperation::InitializeChannels(upgrade) => {
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?
                    .channel_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeChannels12;
                Ok(())
            }
            AccountOperation::InitializeRevisions(upgrade) => {
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?
                    .revision_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeRevisions13;
                Ok(())
            }
            AccountOperation::Groups(operation) => self.group_apply(*operation),
            AccountOperation::Channel { group, channel, file } => {
                self.apply_channel(*group, *channel)?;
                if let Some(file) = file {
                    self.apply_group_file(file)?;
                }
                Ok(())
            }
            AccountOperation::ChannelIntent { intent, file, cancel } => {
                self.change_channel_intent(intent, file, cancel)
            }
            AccountOperation::GroupFile(change) => self.apply_group_file(change),
            AccountOperation::GroupFileEvent { group, file } => {
                self.group_apply(*group)?;
                self.apply_group_file(file)
            }
            AccountOperation::GroupArchive(operation) => self.group_archive_apply(operation),
            AccountOperation::PinOwnAuthority { revision, raw, .. } => {
                let mut p = self.account_profile()?;
                if p.enrollment.authority_revision == revision && p.enrollment.authority == raw {
                    return Ok(());
                }
                p.enrollment.authority_revision = revision;
                p.enrollment.authority = raw;
                p.policy_generation = p
                    .policy_generation
                    .checked_add(1)
                    .ok_or(Error::Bound("account policy generation"))?;
                for entry in &mut p.relationships {
                    entry.policy_generation = entry
                        .policy_generation
                        .checked_add(1)
                        .ok_or(Error::Bound("account policy fanout"))?;
                }
                self.save_account(&p)
            }
            AccountOperation::ConvertRuntime6 {
                relationship,
                metadata,
            } => {
                if self.root.layout.is_contacts() {
                    return Ok(());
                }
                let p = self.runtime_profile()?;
                let mut extension = contacts_root::ContactsRoot::empty([
                    self.root.ledger[0].quota,
                    self.root.ledger[1].quota,
                ]);
                extension.legacy_origin = true;
                for c in 0..2 {
                    extension.upgrade_reserve[c] = self.root.roots[c * 24 + 21]
                        .count
                        .checked_mul(512)
                        .ok_or(Error::Bound("metadata upgrade funding"))?;
                }
                extension.directory.append(relationship.clone())?;
                self.root.layout = RootLayout::RuntimeContacts8;
                self.root.contacts = Some(Box::new(extension));
                let account = RuntimeAccountProfile {
                    version: 1,
                    incarnation: p.incarnation,
                    account: p.account,
                    claim: p.claim,
                    enrollment: p.enrollment,
                    policy_generation: 1,
                    next_author_sequence: p.next_author_sequence,
                    wall_high_water: p.wall_high_water,
                    directory: contacts::Directory {
                        relationships: vec![relationship.clone()],
                    },
                    relationships: vec![RuntimeRelationship {
                        relationship: relationship.id,
                        peer: p.peer,
                        policy_generation: p.policy_generation,
                        metadata,
                    }],
                };
                self.refresh_crypto()?;
                self.save_account(&account)
            }
            AccountOperation::Register {
                relationship,
                metadata,
            } => {
                let mut p = self.account_profile()?;
                if p.directory
                    .relationships
                    .iter()
                    .any(|r| r.id == relationship.id)
                {
                    return Ok(());
                }
                let before = self.root.context_count();
                p.directory.append(relationship.clone())?;
                if relationship.active {
                    return Err(Error::PolicyRejected(
                        "new relationship must await context installation",
                    ));
                }
                p.relationships.push(RuntimeRelationship {
                    relationship: relationship.id,
                    peer: None,
                    policy_generation: 1,
                    metadata,
                });
                let extension = self
                    .root
                    .contacts
                    .as_mut()
                    .ok_or(Error::UnsupportedRuntimeProfile)?;
                extension.directory = p.directory.clone();
                if before == 0 {
                    self.root.contexts = relationship.contexts;
                }
                for c in before..before + 2 {
                    // This is a new bounded context quota, never copied pending debt.
                    let quota = self
                        .root
                        .contacts
                        .as_ref()
                        .ok_or(Error::UnsupportedRuntimeProfile)?
                        .context_quotas[c % 2];
                    let ledger = credits::Ledger::new(quota)?;
                    if c < 2 {
                        self.root.ledger[c] = ledger;
                    } else {
                        let extension = self
                            .root
                            .contacts
                            .as_mut()
                            .ok_or(Error::UnsupportedRuntimeProfile)?;
                        extension.extra_ledgers[c - 2] = ledger;
                    }
                }
                self.refresh_crypto()?;
                self.save_account(&p)
            }
            AccountOperation::SaveRelationship {
                relationship,
                metadata,
                transition,
                ..
            } => {
                let mut p = self.account_profile()?;
                let index = p
                    .relationships
                    .iter()
                    .position(|e| e.relationship == relationship)
                    .ok_or(Error::OwnerMismatch)?;
                p.relationships[index].metadata = metadata;
                match transition {
                    RelationshipTransition::Keep => {}
                    RelationshipTransition::BindPeer(peer) => {
                        p.directory.relationships[index].peer = Some(peer)
                    }
                    RelationshipTransition::StartInstall => {
                        p.directory.relationships[index].irreversible = true
                    }
                    RelationshipTransition::BeginRenewal=>{
                        if !p.directory.relationships[index].renewing{
                            p.directory.relationships[index].active=false;p.directory.relationships[index].renewing=true;
                            p.relationships[index].policy_generation=p.relationships[index].policy_generation.checked_add(1).ok_or(Error::Bound("Renewal policy generation"))?;
                        }
                    }
                    RelationshipTransition::FinishRenewal{..}=>{
                        p.directory.relationships[index].renewing=false;p.directory.relationships[index].active=true;
                    }
                    RelationshipTransition::RetireFailed => {
                        p.directory.relationships[index].retired = true
                    }
                    RelationshipTransition::CancelPending => {
                        p.relationships.pop();
                        p.directory.relationships.pop();
                        for c in index * 2..index * 2 + 2 {
                            if c < 2 {
                                self.root.ledger[c] = credits::Ledger::migration_unfunded(0);
                            } else {
                                self.root
                                    .contacts
                                    .as_mut()
                                    .ok_or(Error::UnsupportedRuntimeProfile)?
                                    .extra_ledgers[c - 2] = credits::Ledger::migration_unfunded(0);
                            }
                        }
                        if index == 0 {
                            self.root.contexts = [[0; 32]; 2];
                        }
                    }
                }
                self.root
                    .contacts
                    .as_mut()
                    .ok_or(Error::UnsupportedRuntimeProfile)?
                    .directory = p.directory.clone();
                self.refresh_crypto()?;
                self.save_account(&p)
            }
        }
    }
    fn refresh_crypto(&mut self) -> Result<()> {
        let extension = self
            .root
            .contacts
            .as_ref()
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        self.crypto = self
            .crypto
            .clone()
            .with_contacts(extension.directory.clone(), extension.legacy_origin)?;
        self.crypto.contexts = self.root.contexts;
        self.tree.crypto = self.crypto.clone();
        self.verified_values = verified_values::VerifiedValues::default();
        self.tree.clear_read_proofs();
        Ok(())
    }
}
