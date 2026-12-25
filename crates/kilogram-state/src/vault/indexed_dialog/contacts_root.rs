//! Explicit account layout. Legacy anchors and their authenticated addresses are
//! retained; only this discriminator permits additional context accounting.
use super::*;
use contacts::{Directory, Peer, Relationship};

pub(super) const ACCOUNT_OWNER: usize = contacts::MAX_CONTEXTS;
const HEADER: &[u8; 11] = b"\x08KGOD2AC\0\x00\x01";
const HEADER_ATTACHMENTS: &[u8; 11] = b"\x09KGOD2AF\0\x00\x01";
const HEADER_GROUPS: &[u8; 11] = b"\x0aKGOD2AG\0\x00\x01";
const HEADER_GROUP_FILES: &[u8; 11] = b"\x0bKGOD2GF\0\x00\x01";
const HEADER_CHANNELS: &[u8; 11] = b"\x0cKGOD2CH\0\x00\x01";
const HEADER_REVISIONS: &[u8; 11] = b"\x0dKGOD2RV\0\x00\x01";
const HEADER_SCOPED: &[u8; 11] = b"\x0eKGOD2SI\0\x00\x01";
const HEADER_READING: &[u8; 11] = b"\x0fKGOD2RD\0\x00\x01";
const HEADER_REPLIES: &[u8; 11] = b"\x10KGOD2RY\0\x00\x01";
const HEADER_REACTIONS: &[u8; 11] = b"\x11KGOD2RX\0\x00\x01";
const HEADER_FORWARDING: &[u8; 11] = b"\x12KGOD2FW\0\x00\x01";
const HEADER_NOTIFICATIONS: &[u8; 11] = b"\x13KGOD2NT\0\x00\x01";
const HEADER_RECOVERY: &[u8; 11] = b"\x14KGOD2RC\0\x00\x01";

#[derive(Clone, Eq, PartialEq)]
pub(super) struct ContactsRoot {
    pub directory: Directory,
    pub legacy_origin: bool,
    pub extra_ledgers: Vec<credits::Ledger>,
    pub account_quota: u64,
    /// Paid once during legacy conversion. Each of the six old Runtime
    /// metadata leaves may need 512 additional node bytes on its first write.
    pub upgrade_reserve: [u64; 2],
    pub context_quotas: [u64; 2],
    pub attachment_upgrade: Option<AttachmentUpgrade>,
    pub group_upgrade: Option<groups::GroupsUpgrade>,
    pub group_file_upgrade: Option<groups::GroupsUpgrade>,
    pub channel_upgrade: Option<groups::GroupsUpgrade>,
    pub revision_upgrade: Option<groups::GroupsUpgrade>,
    pub scoped_upgrade: Option<groups::GroupsUpgrade>,
    pub scoped: Option<Box<scoped_contacts::ScopedDirectory>>,
    pub reading_upgrade: Option<groups::GroupsUpgrade>,
    pub replies_upgrade: Option<groups::GroupsUpgrade>,
    pub reactions_upgrade: Option<groups::GroupsUpgrade>,
    pub forwarding_upgrade: Option<groups::GroupsUpgrade>,
    pub notifications_upgrade: Option<groups::GroupsUpgrade>,
    pub recovery: Option<recovery_root::RecoveryRoot>,
}
impl ContactsRoot {
    pub fn empty(context_quotas: [u64; 2]) -> Self {
        Self {
            directory: Directory::default(),
            legacy_origin: false,
            extra_ledgers: vec![credits::Ledger::migration_unfunded(0); 6],
            account_quota: contacts::CATALOGUE_CAP as u64,
            upgrade_reserve: [0; 2],
            context_quotas,
            attachment_upgrade: None,
            group_upgrade: None,
            group_file_upgrade: None,
            channel_upgrade: None,
            revision_upgrade: None,
            scoped_upgrade: None,
            scoped: None,
            reading_upgrade: None,
            replies_upgrade: None,
            reactions_upgrade: None,
            forwarding_upgrade: None,
            notifications_upgrade: None,
            recovery: None,
        }
    }
}
impl Root {
    pub(super) fn direct_recovery_frozen(&self, context: u8) -> bool {
        let Some(recovery) = self.contacts.as_ref().and_then(|entry| entry.recovery.as_ref()) else {
            return false;
        };
        let index = if let Some(slot) = scoped_contacts::ScopedSlot::from_tag(context) {
            contacts::MAX_RELATIONSHIPS + slot.logical_slot()
        } else {
            usize::from(context) / 2
        };
        index < u8::BITS as usize && recovery.staged & (1 << index) != 0
    }

    pub(super) fn contacts_physical_reserve(&self) -> Result<u64> {
        if self.contacts.is_none() {
            return Ok(0);
        }
        // Existing HEADROOM protects the original two contexts. Each further
        // context funds its repair/temporary/control allocation, including one
        // COW rewrite. Per-context ceilings still confer no physical entitlement.
        let per_context = (REPAIR_POOL + TEMP_CREDIT + 4 * 1024 * 1024)
            .checked_mul(2)
            .ok_or(Error::Bound("contact physical reserve"))?;
        let scoped = self.contacts.as_ref().and_then(|r| r.scoped.as_ref())
            .map_or(0, |directory| directory.occupied_lanes());
        (self.context_count().saturating_sub(2) as u64 + scoped)
            .checked_mul(per_context)
            .and_then(|n| n.checked_add(contacts::CATALOGUE_CAP as u64))
            .and_then(|n| n.checked_add((self.forwarding_capacity() + self.notifications_capacity()
                + self.recovery_catalogue_capacity() + self.recovery_metadata_capacity()) * 2))
            .ok_or(Error::Bound("contact physical reserve"))
    }

    fn forwarding_capacity(&self) -> u64 {
        if self.layout.forwarding() {
            forwarding::PREPAID
        } else {
            0
        }
    }
    fn notifications_capacity(&self) -> u64 {
        if self.layout.notifications() { notifications::PREPAID } else { 0 }
    }
    fn recovery_catalogue_capacity(&self) -> u64 {
        if self.contacts.as_ref().and_then(|root| root.recovery.as_ref()).is_some_and(|recovery| recovery.imported) {
            contacts_runtime::RECOVERY_CATALOGUE_PREPAID
        } else {
            0
        }
    }

    fn recovery_metadata_capacity(&self) -> u64 {
        if self.layout == RootLayout::RuntimeRecovery20 { recovery::METADATA_BYTES } else { 0 }
    }

    pub(super) fn peer_author(&self, c: u8) -> Result<u8> {
        self.context_id(c)?;
        if scoped_contacts::ScopedSlot::from_tag(c).is_some() {
            return Ok(1);
        }
        Ok(if self.contacts.is_some() {
            1 + c / 2
        } else {
            1
        })
    }
    pub(super) fn check_author_slots(&self, c: u8, role: u8, slots: [u8; 2]) -> Result<()> {
        self.context_id(c)?;
        if role > 1 || slots[0] == slots[1] {
            return Err(Error::Integrity("author role mapping"));
        }
        if self.contacts.is_some() {
            let peer = self.peer_author(c)?;
            if slots != if role == 0 { [0, peer] } else { [peer, 0] } {
                return Err(Error::Integrity("contact author mapping"));
            }
        } else if slots.iter().any(|s| *s > 2) {
            return Err(Error::Integrity("legacy author mapping"));
        }
        Ok(())
    }
    pub(super) fn context_count(&self) -> usize {
        self.contacts
            .as_ref()
            .map_or(2, |c| c.directory.relationships.len() * 2)
    }
    pub(super) fn context_id(&self, c: u8) -> Result<Id> {
        if let Some(slot) = scoped_contacts::ScopedSlot::from_tag(c) {
            let pair = self.contacts.as_ref()
                .and_then(|contacts| contacts.scoped.as_ref())
                .ok_or(Error::UnsupportedRuntimeProfile)?
                .pair(slot)?;
            return Ok(pair.wire[slot.wire_slot()]);
        }
        if let Some(contacts) = &self.contacts {
            return Ok(contacts.directory.context(c)?.reference().context);
        }
        self.contexts
            .get(usize::from(c))
            .copied()
            .ok_or(Error::Bound("legacy context"))
    }

    pub(super) fn scoped_incarnation(&self, c: u8) -> Result<Option<Id>> {
        let Some(slot) = scoped_contacts::ScopedSlot::from_tag(c) else {
            return Ok(None);
        };
        let directory = self.contacts.as_ref().and_then(|r| r.scoped.as_ref())
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        Ok(Some(directory.pair(slot)?.scope.incarnation))
    }

    pub(super) fn contact_reference(&self, c: u8) -> Result<Option<contacts::ContextRef>> {
        let Some(contacts) = &self.contacts else {
            return Ok(None);
        };
        if let Some(slot) = scoped_contacts::ScopedSlot::from_tag(c) {
            let pair = contacts.scoped.as_ref().ok_or(Error::OwnerMismatch)?.pair(slot)?;
            return Ok(Some(contacts::ContextRef {
                relationship: pair.card,
                context: pair.wire[slot.wire_slot()],
            }));
        }
        Ok(Some(contacts.directory.context(c)?.reference()))
    }
    pub(super) fn context_base(&self, c: usize) -> Result<usize> {
        let tag = u8::try_from(c).map_err(|_| Error::Bound("context"))?;
        self.context_id(tag)?;
        if let Some(slot) = scoped_contacts::ScopedSlot::from_tag(tag) {
            return Ok(types::CONTACT_ROOTS + usize::from(slot.ordinal()) * 24);
        }
        Ok(if c < 2 {
            c * 24
        } else {
            types::LEGACY_ROOTS + (c - 2) * 24
        })
    }
    pub(super) fn ledger(&self, c: u8) -> Result<&credits::Ledger> {
        self.context_id(c)?;
        if let Some(slot) = scoped_contacts::ScopedSlot::from_tag(c) {
            return self.contacts.as_ref().and_then(|r| r.scoped.as_ref())
                .and_then(|directory| directory.ledger(slot))
                .ok_or(Error::Bound("scoped ledger"));
        }
        if c < 2 {
            Ok(&self.ledger[usize::from(c)])
        } else {
            self.contacts
                .as_ref()
                .and_then(|r| r.extra_ledgers.get(usize::from(c) - 2))
                .ok_or(Error::Bound("contact ledger"))
        }
    }
    pub(super) fn ledger_mut(&mut self, c: u8) -> Result<&mut credits::Ledger> {
        self.context_id(c)?;
        if let Some(slot) = scoped_contacts::ScopedSlot::from_tag(c) {
            return self.contacts.as_mut().and_then(|r| r.scoped.as_mut())
                .and_then(|directory| directory.ledger_mut(slot))
                .ok_or(Error::Bound("scoped ledger"));
        }
        if c < 2 {
            Ok(&mut self.ledger[usize::from(c)])
        } else {
            self.contacts
                .as_mut()
                .and_then(|r| r.extra_ledgers.get_mut(usize::from(c) - 2))
                .ok_or(Error::Bound("contact ledger"))
        }
    }
    pub(super) fn all_totals(&self) -> Result<([u64; types::OWNERS], [u64; types::OWNERS])> {
        let mut used = [0u64; types::OWNERS];
        let mut reserved = [0u64; types::OWNERS];
        for root in self.roots.iter() {
            for c in 0..types::OWNERS {
                used[c] = used[c]
                    .checked_add(root.used[c])
                    .ok_or(Error::Bound("used total"))?;
                reserved[c] = reserved[c]
                    .checked_add(root.reserved[c])
                    .ok_or(Error::Bound("reserved total"))?;
            }
        }
        Ok((used, reserved))
    }
    pub(super) fn crypto(&self, master: &Id) -> Result<Crypto> {
        let crypto = Crypto::new(master, self.incarnation, self.contexts, self.account);
        if let Some(contacts) = &self.contacts {
            let mut crypto = crypto.with_contacts(contacts.directory.clone(), contacts.legacy_origin)?;
            crypto.scoped = contacts.scoped.as_ref().map(|directory| directory.crypto_addresses());
            crypto.recovery = contacts.recovery.clone().map(std::sync::Arc::new);
            Ok(crypto)
        } else {
            Ok(crypto)
        }
    }
    pub(super) fn commit_stamp(&self) -> [u8; 72] {
        let mut stamp = [0; 72];
        stamp[..8].copy_from_slice(&self.generation.to_be_bytes());
        stamp[8..40].copy_from_slice(&self.commit_id);
        stamp[40..].copy_from_slice(&self.request_digest);
        stamp
    }

    pub(super) fn encode_contacts(&self) -> Zeroizing<Vec<u8>> {
        self.encode_sections(&mut [0; 6])
    }

    // Keep a single canonical serialization for upgrades, proofs and disk.
    // These three spans locate the frequently changing fields within it.
    pub(super) fn encode_sections(&self, cuts: &mut [usize; 6]) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(16 * 1024));
        out.extend_from_slice(match self.layout {
            RootLayout::RuntimeReading15 => HEADER_READING,
            RootLayout::RuntimeReplies16 => HEADER_REPLIES,
            RootLayout::RuntimeReactions17 => HEADER_REACTIONS,
            RootLayout::RuntimeForwarding18 => HEADER_FORWARDING,
            RootLayout::RuntimeNotifications19 => HEADER_NOTIFICATIONS,
            RootLayout::RuntimeRecovery20 => HEADER_RECOVERY,
            RootLayout::RuntimeScoped14 => HEADER_SCOPED,
            RootLayout::RuntimeRevisions13 => HEADER_REVISIONS,
            RootLayout::RuntimeChannels12 => HEADER_CHANNELS,
            RootLayout::RuntimeGroupFiles11 => HEADER_GROUP_FILES,
            RootLayout::RuntimeGroups10 => HEADER_GROUPS,
            RootLayout::RuntimeAttachments9 => HEADER_ATTACHMENTS,
            _ => HEADER,
        });
        for id in [
            self.incarnation,
            self.account,
            self.claim,
            *self.signing,
            *self.encryption,
            self.contexts[0],
            self.contexts[1],
        ] {
            out.extend_from_slice(&id);
        }
        cuts[0] = out.len();
        out.extend_from_slice(&self.commit_stamp());
        cuts[1] = out.len();
        // A missing extension is deliberately not a decodable contacts anchor.
        let Some(contacts) = &self.contacts else {
            return out;
        };
        out.push(u8::from(contacts.legacy_origin));
        out.extend_from_slice(&contacts.account_quota.to_be_bytes());
        for n in contacts
            .upgrade_reserve
            .into_iter()
            .chain(contacts.context_quotas)
        {
            out.extend_from_slice(&n.to_be_bytes());
        }
        out.push(contacts.directory.relationships.len() as u8);
        for r in &contacts.directory.relationships {
            for id in [r.id, r.invitation, r.contexts[0], r.contexts[1]] {
                out.extend_from_slice(&id);
            }
            out.push(
                u8::from(r.active) | (u8::from(r.irreversible) << 1) | (u8::from(r.retired) << 2) | (u8::from(r.renewing)<<3),
            );
            out.push(u8::from(r.peer.is_some()));
            if let Some(p) = &r.peer {
                for id in [p.account, p.device, p.certificate] {
                    out.extend_from_slice(&id);
                }
            }
        }
        let count = self
            .roots
            .iter()
            .filter(|s| **s != Summary::default())
            .count();
        cuts[2] = out.len();
        out.extend_from_slice(&(count as u16).to_be_bytes());
        for (slot, summary) in self.roots.iter().enumerate() {
            if *summary != Summary::default() {
                if self.layout.scoped() {
                    out.extend_from_slice(&(slot as u16).to_be_bytes());
                } else {
                    out.push(slot as u8);
                }
                summary.encode_contacts(&mut out);
            }
        }
        cuts[3] = out.len();
        for ledger in &self.ledger {
            ledger.encode(&mut out);
        }
        for ledger in &contacts.extra_ledgers {
            ledger.encode(&mut out);
        }
        if !contacts.directory.relationships.is_empty() {
            cuts[3] = out.len();
        }
        if let Some(upgrade) = &contacts.attachment_upgrade {
            out.extend_from_slice(&upgrade.source_generation.to_be_bytes());
            out.extend_from_slice(&upgrade.source_digest);
            out.extend_from_slice(&upgrade.token);
        }
        if let Some(upgrade) = &contacts.group_upgrade {
            out.extend_from_slice(&upgrade.source_generation.to_be_bytes());
            out.extend_from_slice(&upgrade.source_digest);
            out.extend_from_slice(&upgrade.token);
        }
        if let Some(upgrade) = &contacts.group_file_upgrade {
            out.extend_from_slice(&upgrade.source_generation.to_be_bytes());
            out.extend_from_slice(&upgrade.source_digest);
            out.extend_from_slice(&upgrade.token);
        }
        if let Some(upgrade) = &contacts.channel_upgrade {
            out.extend_from_slice(&upgrade.source_generation.to_be_bytes());
            out.extend_from_slice(&upgrade.source_digest);
            out.extend_from_slice(&upgrade.token);
        }
        if let Some(upgrade) = &contacts.revision_upgrade {
            out.extend_from_slice(&upgrade.source_generation.to_be_bytes());
            out.extend_from_slice(&upgrade.source_digest);
            out.extend_from_slice(&upgrade.token);
        }
        if let Some(upgrade) = &contacts.scoped_upgrade {
            out.extend_from_slice(&upgrade.source_generation.to_be_bytes());
            out.extend_from_slice(&upgrade.source_digest);
            out.extend_from_slice(&upgrade.token);
        }
        cuts[4] = out.len();
        if let Some(scoped) = &contacts.scoped {
            scoped.encode(&mut out);
        }
        cuts[5] = out.len();
        if let Some(upgrade) = &contacts.reading_upgrade {
            out.extend_from_slice(&upgrade.source_generation.to_be_bytes());
            out.extend_from_slice(&upgrade.source_digest);
            out.extend_from_slice(&upgrade.token);
        }
        if let Some(upgrade) = &contacts.replies_upgrade {
            out.extend_from_slice(&upgrade.source_generation.to_be_bytes());
            out.extend_from_slice(&upgrade.source_digest);
            out.extend_from_slice(&upgrade.token);
        }
        if let Some(upgrade) = &contacts.reactions_upgrade {
            out.extend_from_slice(&upgrade.source_generation.to_be_bytes());
            out.extend_from_slice(&upgrade.source_digest);
            out.extend_from_slice(&upgrade.token);
        }
        if let Some(upgrade) = &contacts.forwarding_upgrade {
            out.extend_from_slice(&upgrade.source_generation.to_be_bytes());
            out.extend_from_slice(&upgrade.source_digest);
            out.extend_from_slice(&upgrade.token);
        }
        if let Some(upgrade) = &contacts.notifications_upgrade {
            out.extend_from_slice(&upgrade.source_generation.to_be_bytes());
            out.extend_from_slice(&upgrade.source_digest);
            out.extend_from_slice(&upgrade.token);
        }
        if let Some(recovery) = &contacts.recovery {
            recovery.encode(&mut out);
        }
        out
    }
    pub(super) fn decode_contacts(raw: &[u8]) -> Result<Self> {
        let mut r = Reader::new(raw);
        let layout = match r.take(HEADER.len())? {
            raw if raw == HEADER => RootLayout::RuntimeContacts8,
            raw if raw == HEADER_ATTACHMENTS => RootLayout::RuntimeAttachments9,
            raw if raw == HEADER_GROUPS => RootLayout::RuntimeGroups10,
            raw if raw == HEADER_GROUP_FILES => RootLayout::RuntimeGroupFiles11,
            raw if raw == HEADER_CHANNELS => RootLayout::RuntimeChannels12,
            raw if raw == HEADER_REVISIONS => RootLayout::RuntimeRevisions13,
            raw if raw == HEADER_READING => RootLayout::RuntimeReading15,
            raw if raw == HEADER_REPLIES => RootLayout::RuntimeReplies16,
            raw if raw == HEADER_REACTIONS => RootLayout::RuntimeReactions17,
            raw if raw == HEADER_FORWARDING => RootLayout::RuntimeForwarding18,
            raw if raw == HEADER_NOTIFICATIONS => RootLayout::RuntimeNotifications19,
            raw if raw == HEADER_RECOVERY => RootLayout::RuntimeRecovery20,
            raw if raw == HEADER_SCOPED => RootLayout::RuntimeScoped14,
            _ => return Err(Error::Integrity("contacts anchor version")),
        };
        let incarnation = r.id()?;
        let account = r.id()?;
        let claim = r.id()?;
        let signing = Zeroizing::new(r.id()?);
        let encryption = Zeroizing::new(r.id()?);
        let contexts = [r.id()?, r.id()?];
        let generation = r.u64()?;
        let commit_id = r.id()?;
        let request_digest = r.id()?;
        let legacy_origin = flag(&mut r)?;
        let account_quota = r.u64()?;
        let upgrade_reserve = [r.u64()?, r.u64()?];
        let context_quotas = [r.u64()?, r.u64()?];
        let count = usize::from(r.byte()?);
        if count > contacts::MAX_RELATIONSHIPS {
            return Err(Error::Integrity("contacts anchor capacity"));
        }
        let mut relationships = Vec::with_capacity(count);
        for _ in 0..count {
            let id = r.id()?;
            let invitation = r.id()?;
            let contexts = [r.id()?, r.id()?];
            let flags = r.byte()?;
            if flags > 15 {
                return Err(Error::Integrity("relationship phase flags"));
            }
            let active = flags & 1 != 0;
            let irreversible = flags & 2 != 0;
            let retired = flags & 4 != 0;
            let renewing=flags&8!=0;
            let peer = if flag(&mut r)? {
                Some(Peer {
                    account: r.id()?,
                    device: r.id()?,
                    certificate: r.id()?,
                })
            } else {
                None
            };
            relationships.push(Relationship {
                id,
                invitation,
                contexts,
                peer,
                active,
                irreversible,
                retired,
                renewing,
            });
        }
        let wide = layout.scoped();
        let roots_limit = if wide { ROOTS } else { types::CONTACT_ROOTS };
        let count = usize::from(r.u16()?);
        if count > roots_limit {
            return Err(Error::Integrity("contacts root count"));
        }
        let mut roots = empty_roots()?;
        let mut last = None;
        for _ in 0..count {
            let slot = if wide { usize::from(r.u16()?) } else { usize::from(r.byte()?) };
            if slot >= roots_limit || last.is_some_and(|last| slot <= last) {
                return Err(Error::Integrity("contacts root ordering"));
            }
            let summary = Summary::decode_contacts(&mut r)?;
            if summary.count == 0 {
                return Err(Error::Integrity("contacts nonempty root"));
            }
            roots[slot] = summary;
            last = Some(slot);
        }
        let ledger = [
            credits::Ledger::decode(&mut r)?,
            credits::Ledger::decode(&mut r)?,
        ];
        let mut extra_ledgers = Vec::with_capacity(6);
        for _ in 0..6 {
            extra_ledgers.push(credits::Ledger::decode(&mut r)?);
        }
        let attachment_upgrade = if layout.supports_attachments() {
            let source_generation = r.u64()?;
            if source_generation >= generation {
                return Err(Error::Integrity("attachment anchor predecessor"));
            }
            Some(AttachmentUpgrade { source_generation, source_digest: r.id()?, token: r.id()? })
        } else {
            None
        };
        let group_upgrade = if layout.supports_groups() {
            let source_generation = r.u64()?;
            if source_generation >= generation {
                return Err(Error::Integrity("group anchor predecessor"));
            }
            Some(groups::GroupsUpgrade {
                source_generation,
                source_digest: r.id()?,
                token: r.id()?,
            })
        } else {
            None
        };
        let group_file_upgrade = if layout.supports_group_files() {
            let source_generation = r.u64()?;
            if source_generation >= generation {
                return Err(Error::Integrity("group file anchor predecessor"));
            }
            Some(groups::GroupsUpgrade {
                source_generation,
                source_digest: r.id()?,
                token: r.id()?,
            })
        } else {
            None
        };
        let channel_upgrade = if layout.supports_channels() {
            let source_generation = r.u64()?;
            if source_generation >= generation {
                return Err(Error::Integrity("channel anchor predecessor"));
            }
            Some(groups::GroupsUpgrade {
                source_generation,
                source_digest: r.id()?,
                token: r.id()?,
            })
        } else {
            None
        };
        let revision_upgrade = if layout.supports_revisions() {
            let source_generation = r.u64()?;
            if source_generation >= generation {
                return Err(Error::Integrity("revision anchor predecessor"));
            }
            Some(groups::GroupsUpgrade {
                source_generation,
                source_digest: r.id()?,
                token: r.id()?,
            })
        } else {
            None
        };
        let (scoped_upgrade, scoped) = if wide {
            let source_generation = r.u64()?;
            if source_generation >= generation {
                return Err(Error::Integrity("scoped anchor predecessor"));
            }
            let upgrade = groups::GroupsUpgrade {
                source_generation,
                source_digest: r.id()?,
                token: r.id()?,
            };
            (Some(upgrade), Some(Box::new(scoped_contacts::ScopedDirectory::decode(&mut r)?)))
        } else {
            (None, None)
        };
        let reading_upgrade = if layout.reading() {
            let source_generation = r.u64()?;
            if source_generation >= generation {
                return Err(Error::Integrity("reading anchor predecessor"));
            }
            Some(groups::GroupsUpgrade { source_generation, source_digest: r.id()?, token: r.id()? })
        } else {
            None
        };
        let replies_upgrade = if layout.replies() {
            let source_generation = r.u64()?;
            if source_generation >= generation {
                return Err(Error::Integrity("replies anchor predecessor"));
            }
            Some(groups::GroupsUpgrade { source_generation, source_digest: r.id()?, token: r.id()? })
        } else {
            None
        };
        let reactions_upgrade = if layout.reactions() {
            let source_generation = r.u64()?;
            if source_generation >= generation {
                return Err(Error::Integrity("reactions anchor predecessor"));
            }
            Some(groups::GroupsUpgrade { source_generation, source_digest: r.id()?, token: r.id()? })
        } else {
            None
        };
        let forwarding_upgrade = if layout.forwarding() {
            let source_generation = r.u64()?;
            if source_generation >= generation {
                return Err(Error::Integrity("forwarding anchor predecessor"));
            }
            Some(groups::GroupsUpgrade { source_generation, source_digest: r.id()?, token: r.id()? })
        } else {
            None
        };
        let notifications_upgrade = if layout.notifications() {
            let source_generation = r.u64()?;
            if source_generation >= generation {
                return Err(Error::Integrity("notifications anchor predecessor"));
            }
            Some(groups::GroupsUpgrade { source_generation, source_digest: r.id()?, token: r.id()? })
        } else {
            None
        };
        let recovery = if layout == RootLayout::RuntimeRecovery20 {
            Some(recovery_root::RecoveryRoot::decode(&mut r)?)
        } else {
            None
        };
        r.end()?;
        let result = Self {
            layout,
            incarnation,
            account,
            claim,
            signing,
            encryption,
            contexts,
            generation,
            commit_id,
            request_digest,
            roots,
            ledger,
            contacts: Some(Box::new(ContactsRoot {
                directory: Directory { relationships },
                legacy_origin,
                extra_ledgers,
                account_quota,
                upgrade_reserve,
                context_quotas,
                attachment_upgrade,
                group_upgrade,
                group_file_upgrade,
                channel_upgrade,
                revision_upgrade,
                scoped_upgrade,
                scoped,
                reading_upgrade,
                replies_upgrade,
                reactions_upgrade,
                forwarding_upgrade,
                notifications_upgrade,
                recovery,
            })),
        };
        result.check_contacts()?;
        Ok(result)
    }
    pub(super) fn check_contacts(&self) -> Result<()> {
        self.checked_sections(&mut [0; 6]).map(|_| ())
    }

    pub(super) fn checked_sections(&self, cuts: &mut [usize; 6]) -> Result<Zeroizing<Vec<u8>>> {
        let extension = self
            .contacts
            .as_ref()
            .ok_or(Error::Integrity("contacts extension missing"))?;
        if (self.layout == RootLayout::RuntimeRecovery20) != extension.recovery.is_some() {
            return Err(Error::Integrity("recovery root layout"));
        }
        if let Some(recovery) = &extension.recovery {
            recovery.check(self)?;
        }
        if self.layout.supports_groups() != extension.group_upgrade.is_some()
            || extension.group_upgrade.as_ref().is_some_and(|upgrade| {
                upgrade.source_generation == 0 || upgrade.source_generation > self.generation
                    || upgrade.source_digest == [0; 32] || upgrade.token == [0; 32]
            })
        {
            return Err(Error::Integrity("group anchor predecessor"));
        }
        if self.layout.supports_group_files() != extension.group_file_upgrade.is_some()
            || extension.group_file_upgrade.as_ref().is_some_and(|upgrade| {
                upgrade.source_generation == 0 || upgrade.source_generation > self.generation
                    || upgrade.source_digest == [0; 32] || upgrade.token == [0; 32]
                    || extension.group_upgrade.as_ref().is_none_or(|old| {
                        old.source_generation >= upgrade.source_generation
                    })
            })
        {
            return Err(Error::Integrity("group file anchor predecessor"));
        }
        if self.layout.supports_channels() != extension.channel_upgrade.is_some()
            || extension.channel_upgrade.as_ref().is_some_and(|upgrade| {
                upgrade.source_generation == 0 || upgrade.source_generation > self.generation
                    || upgrade.source_digest == [0; 32] || upgrade.token == [0; 32]
                    || extension.group_file_upgrade.as_ref().is_none_or(|old| {
                        old.source_generation >= upgrade.source_generation
                    })
            })
        {
            return Err(Error::Integrity("channel anchor predecessor"));
        }
        if self.layout.supports_revisions() != extension.revision_upgrade.is_some()
            || extension.revision_upgrade.as_ref().is_some_and(|upgrade| {
                upgrade.source_generation == 0 || upgrade.source_generation > self.generation
                    || upgrade.source_digest == [0; 32] || upgrade.token == [0; 32]
                    || extension.channel_upgrade.as_ref().is_none_or(|old| {
                        old.source_generation >= upgrade.source_generation
                    })
            })
        {
            return Err(Error::Integrity("revision anchor predecessor"));
        }
        if self.layout.supports_attachments() != extension.attachment_upgrade.is_some()
            || extension.attachment_upgrade.as_ref().is_some_and(|upgrade| {
                upgrade.source_generation == 0 || upgrade.source_generation > self.generation
                    || upgrade.source_digest == [0; 32] || upgrade.token == [0; 32]
            })
        {
            return Err(Error::Integrity("attachment anchor conversion witness"));
        }
        extension.directory.validate()?;
        if self.layout.scoped() != extension.scoped_upgrade.is_some()
            || extension.scoped_upgrade.is_some() != extension.scoped.is_some()
            || extension.scoped_upgrade.as_ref().is_some_and(|upgrade| {
                upgrade.source_generation == 0 || upgrade.source_generation > self.generation
                    || upgrade.source_digest == [0; 32] || upgrade.token == [0; 32]
                    || extension.revision_upgrade.as_ref().is_none_or(|old| {
                        old.source_generation >= upgrade.source_generation
                    })
            })
        {
            return Err(Error::Integrity("scoped anchor predecessor"));
        }
        if self.layout.reading() != extension.reading_upgrade.is_some()
            || extension.reading_upgrade.as_ref().is_some_and(|upgrade| {
                upgrade.source_generation > self.generation || upgrade.source_digest == [0; 32]
                    || upgrade.token == [0; 32] || extension.scoped_upgrade.as_ref().is_none_or(|old| {
                        old.source_generation >= upgrade.source_generation
                    })
            })
        {
            return Err(Error::Integrity("reading anchor predecessor"));
        }
        if self.layout.replies() != extension.replies_upgrade.is_some()
            || extension.replies_upgrade.as_ref().is_some_and(|upgrade| {
                upgrade.source_generation > self.generation || upgrade.source_digest == [0; 32]
                    || upgrade.token == [0; 32] || extension.reading_upgrade.as_ref().is_none_or(|old| {
                        old.source_generation >= upgrade.source_generation
                    })
            })
        {
            return Err(Error::Integrity("replies anchor predecessor"));
        }
        if self.layout.reactions() != extension.reactions_upgrade.is_some()
            || extension.reactions_upgrade.as_ref().is_some_and(|upgrade| {
                upgrade.source_generation > self.generation || upgrade.source_digest == [0; 32]
                    || upgrade.token == [0; 32] || extension.replies_upgrade.as_ref().is_none_or(|old| {
                        old.source_generation >= upgrade.source_generation
                    })
            })
        {
            return Err(Error::Integrity("reactions anchor predecessor"));
        }
        if self.layout.forwarding() != extension.forwarding_upgrade.is_some()
            || extension.forwarding_upgrade.as_ref().is_some_and(|upgrade| {
                upgrade.source_generation > self.generation || upgrade.source_digest == [0; 32]
                    || upgrade.token == [0; 32] || extension.reactions_upgrade.as_ref().is_none_or(|old| {
                        old.source_generation >= upgrade.source_generation
                    })
            })
        {
            return Err(Error::Integrity("forwarding anchor predecessor"));
        }
        if self.layout.notifications() != extension.notifications_upgrade.is_some()
            || extension.notifications_upgrade.as_ref().is_some_and(|upgrade| {
                upgrade.source_generation > self.generation || upgrade.source_digest == [0; 32]
                    || upgrade.token == [0; 32] || extension.forwarding_upgrade.as_ref().is_none_or(|old| {
                        old.source_generation >= upgrade.source_generation
                    })
            })
        {
            return Err(Error::Integrity("notifications anchor predecessor"));
        }
        if let Some(scoped) = &extension.scoped {
            scoped.validate(&extension.directory)?;
        }
        if extension
            .directory
            .relationships
            .iter()
            .any(|r| r.peer.as_ref().is_some_and(|p| p.account == self.account))
        {
            return Err(Error::Integrity("own account cannot be its contact"));
        }
        if self.account == [0; 32]
            || self.claim == [0; 32]
            || self.incarnation == [0; 32]
            || self.generation == 0
            || extension.extra_ledgers.len() != 6
            || extension.account_quota != contacts::CATALOGUE_CAP as u64
        {
            return Err(Error::Integrity("contacts anchor identity/capacity"));
        }
        let n = self.context_count();
        if extension
            .upgrade_reserve
            .iter()
            .any(|r| *r > 6 * 512 || r % 512 != 0)
            || (!extension.legacy_origin && extension.upgrade_reserve != [0; 2])
            || extension
                .context_quotas
                .iter()
                .any(|q| *q < REPAIR_POOL + TEMP_CREDIT)
        {
            return Err(Error::Integrity("contacts metadata reserve/configuration"));
        }
        let attachment_capacity = if self.layout.supports_attachments() { attachments::CAPACITY as u64 + 1097 } else { 0 };
        let reading_slots = if self.layout.reading() { u64::from(reading::SLOTS) } else { 0 };
        let reading_capacity = if self.layout.reading() { reading::PREPAID } else { 0 };
        let forwarding_capacity = self.forwarding_capacity();
        let notifications_capacity = self.notifications_capacity();
        let recovery_catalogue_capacity = self.recovery_catalogue_capacity();
        if self.roots[58].count != 1 + u64::from(attachment_capacity != 0) + reading_slots
            + u64::from(forwarding_capacity != 0) + u64::from(notifications_capacity != 0)
            + u64::from(recovery_catalogue_capacity != 0)
            || self.roots[58].used[ACCOUNT_OWNER]
                .checked_add(self.roots[58].reserved[ACCOUNT_OWNER])
                != Some(contacts_runtime::ACCOUNT_BYTES as u64 + 1097 + attachment_capacity + reading_capacity
                    + forwarding_capacity + notifications_capacity + recovery_catalogue_capacity)
        {
            return Err(Error::Integrity("account catalogue prepaid root"));
        }
        if extension.legacy_origin && n < 2
            || self.contexts
                != extension
                    .directory
                    .relationships
                    .first()
                    .map_or([[0; 32]; 2], |r| r.contexts)
        {
            return Err(Error::Integrity("contacts legacy origin"));
        }
        for (slot, summary) in self.roots.iter().enumerate() {
            if summary.count == 0 && *summary != Summary::default() {
                return Err(Error::Integrity("contacts empty root"));
            }
            if slot >= types::CONTACT_ROOTS {
                if *summary == Summary::default() {
                    continue;
                }
                let (scoped, namespace) = scoped_contacts::tree_position(slot)?;
                let directory = extension.scoped.as_ref().ok_or(Error::Integrity("scoped root in old layout"))?;
                directory.pair(scoped)?;
                if !matches!(namespace, 0..=16 | 20 | 21 | 33)
                    || (0..types::OWNERS)
                        .any(|c| c != usize::from(scoped.ordinal()) && (summary.used[c] != 0 || summary.reserved[c] != 0))
                {
                    return Err(Error::Integrity("scoped root namespace/owner"));
                }
                continue;
            }
            let owner = if slot < 48 {
                Some(slot / 24)
            } else if slot >= 64 {
                Some(2 + (slot - 64) / 24)
            } else if slot == 58 || (self.layout.supports_groups() && (60..64).contains(&slot))
                || (self.layout.reactions() && slot == types::REACTION_ROOT)
                || (self.layout == RootLayout::RuntimeRecovery20 && slot == types::RECOVERY_ROOT)
            {
                Some(ACCOUNT_OWNER)
            } else {
                None
            };
            if let Some(owner) = owner {
                if owner != ACCOUNT_OWNER && owner >= n && *summary != Summary::default() {
                    return Err(Error::Integrity("unregistered contact root"));
                }
                if (0..types::OWNERS)
                    .any(|c| c != owner && (summary.used[c] != 0 || summary.reserved[c] != 0))
                {
                    return Err(Error::Integrity("contacts root credit owner"));
                }
                let namespace = if slot < 48 {
                    slot % 24
                } else if slot >= 64 {
                    (slot - 64) % 24
                } else {
                    27
                };
                // Author indices are account-wide; obsolete pair-local author and migration roots are absent.
                if matches!(namespace, 17..=19 | 23) && *summary != Summary::default() {
                    return Err(Error::Integrity("contacts reserved local root"));
                }
                if namespace == 22
                    && !(slot == 22 && extension.legacy_origin)
                    && *summary != Summary::default()
                {
                    return Err(Error::Integrity("contacts obsolete profile root"));
                }
            } else if !matches!(slot,48..=50 | 56..=57 | 59) && *summary != Summary::default() {
                return Err(Error::Integrity("contacts reserved account root"));
            } else if summary.used[ACCOUNT_OWNER] != 0
                || summary.reserved[ACCOUNT_OWNER] != 0
                || (n..ACCOUNT_OWNER).any(|c| {
                    let scoped = slot == 59
                        && scoped_contacts::ScopedSlot::from_ordinal(c as u8)
                            .and_then(|s| extension.scoped.as_ref()?.ledger(s)).is_some();
                    !scoped && (summary.used[c] != 0 || summary.reserved[c] != 0)
                })
            {
                return Err(Error::Integrity("contacts account index owner"));
            }
        }
        let (used, reserved) = self.all_totals()?;
        for c in 0..n {
            let scoped = scoped_contacts::ScopedSlot::from_ordinal(c as u8)
                .and_then(|slot| extension.scoped.as_ref()?.ledger(slot));
            let scoped_protected = if let Some(scoped) = scoped {
                if scoped.quota != extension.context_quotas[c % 2] {
                    return Err(Error::Integrity("scoped contact quota binding"));
                }
                scoped.check(0, 0)?;
                scoped.protected()?
            } else {
                0
            };
            let upgrade = if c < 2 {
                extension.upgrade_reserve[c]
            } else {
                0
            };
            self.ledger(c as u8)?.check(
                used[c],
                reserved[c]
                    .checked_add(upgrade)
                    .and_then(|bytes| bytes.checked_add(scoped_protected))
                    .ok_or(Error::Bound("upgrade reserve"))?,
            )?;
            let base = self.context_base(c)?;
            let control = [13, 14, 15, 21, 22].into_iter().try_fold(0u64, |sum, ns| {
                sum.checked_add(self.roots[base + ns].used[c])
                    .and_then(|v| v.checked_add(self.roots[base + ns].reserved[c]))
                    .ok_or(Error::Bound("contacts control budget"))
            })?;
            if control
                .checked_add(upgrade)
                .is_none_or(|v| v > 4 * 1024 * 1024)
            {
                return Err(Error::Quota);
            }
        }
        for c in n..contacts::MAX_CONTEXTS {
            let ledger = if c < 2 {
                &self.ledger[c]
            } else {
                &extension.extra_ledgers[c - 2]
            };
            if *ledger != credits::Ledger::migration_unfunded(0) {
                return Err(Error::Integrity("unregistered contact credit"));
            }
            if let Some(scoped) = scoped_contacts::ScopedSlot::from_ordinal(c as u8)
                .and_then(|slot| extension.scoped.as_ref()?.ledger(slot))
            {
                if scoped.quota != extension.context_quotas[c % 2] {
                    return Err(Error::Integrity("scoped contact quota binding"));
                }
                let archived = extension.recovery.as_ref().map_or(0, |row| row.archived[c]);
                let charge = used[c].checked_add(archived).ok_or(Error::Bound("scoped archive usage"))?;
                scoped.check(charge, reserved[c])?;
            }
        }
        let group_charge = self.roots[60..64].iter()
            .chain(std::iter::once(&self.roots[types::REACTION_ROOT]))
            .try_fold(0u64, |total, root| {
            total.checked_add(root.used[ACCOUNT_OWNER])
                .and_then(|v| v.checked_add(root.reserved[ACCOUNT_OWNER]))
                .ok_or(Error::Bound("group reserve"))
        })?;
        let recovery_charge = self.roots[types::RECOVERY_ROOT].used[ACCOUNT_OWNER]
            .checked_add(self.roots[types::RECOVERY_ROOT].reserved[ACCOUNT_OWNER])
            .ok_or(Error::Bound("recovery reserve"))?;
        // The exact slot charge is validated above. It cannot consume the
        // pre-existing catalogue/ordinary request allowance.
        if group_charge > groups::GROUP_QUOTA
            || recovery_charge > self.recovery_metadata_capacity()
            || used[ACCOUNT_OWNER]
            .checked_add(reserved[ACCOUNT_OWNER])
            .and_then(|total| total.checked_sub(group_charge))
            .and_then(|total| total.checked_sub(forwarding_capacity))
            .and_then(|total| total.checked_sub(recovery_catalogue_capacity))
            .and_then(|total| total.checked_sub(recovery_charge))
            .is_none_or(|v| v > extension.account_quota)
        {
            return Err(Error::Quota);
        }
        // This is a fixed-format upper bound, not an enlarged legacy anchor cap.
        let bytes = self.encode_sections(cuts);
        if bytes.len() > 16 * 1024 {
            return Err(Error::Bound("contacts anchor cap"));
        }
        Ok(bytes)
    }
}
impl Crypto {
    pub(super) fn rebind(&self, root: &Root) -> Result<Self> {
        let mut next = self.clone();
        next.contexts = root.contexts;
        next.contacts = None;
        next.scoped = None;
        next.recovery = None;
        if let Some(contacts) = &root.contacts {
            next = next.with_contacts(contacts.directory.clone(), contacts.legacy_origin)?;
            next.scoped = contacts.scoped.as_ref().map(|directory| directory.crypto_addresses());
            next.recovery = contacts.recovery.clone().map(std::sync::Arc::new);
        }
        Ok(next)
    }
}
fn flag(r: &mut Reader<'_>) -> Result<bool> {
    match r.byte()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Error::Integrity("contacts boolean")),
    }
}
