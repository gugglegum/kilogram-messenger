//! Only small authenticated generation selectors and accounting totals live
//! in the Root. The archived tree summaries are sealed account metadata.
use super::*;

const LANES: usize = contacts::MAX_CONTEXTS;

#[derive(Clone, Eq, PartialEq)]
pub(super) struct RecoveryRoot {
    pub upgrade: groups::GroupsUpgrade,
    pub imported: bool,
    /// One bit per physical lane family and logical card. Old archived
    /// relationships never inherit the freeze for their scoped successor.
    pub staged: u8,
    pub domain: [Option<Id>; LANES],
    pub archived: [u64; LANES],
}

impl RecoveryRoot {
    pub(super) fn new(upgrade: groups::GroupsUpgrade, imported: bool) -> Self {
        Self {
            upgrade,
            imported,
            staged: 0,
            domain: [None; LANES],
            archived: [0; LANES],
        }
    }

    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        out.extend(self.upgrade.source_generation.to_be_bytes());
        out.extend(self.upgrade.source_digest);
        out.extend(self.upgrade.token);
        out.push(u8::from(self.imported));
        out.push(self.staged);
        for (domain, archived) in self.domain.iter().zip(self.archived) {
            out.push(u8::from(domain.is_some()));
            if let Some(domain) = domain {
                out.extend(domain);
            }
            out.extend(archived.to_be_bytes());
        }
    }

    pub(super) fn decode(raw: &mut Reader<'_>) -> Result<Self> {
        let upgrade = groups::GroupsUpgrade {
            source_generation: raw.u64()?,
            source_digest: raw.id()?,
            token: raw.id()?,
        };
        let imported = match raw.byte()? {
            0 => false,
            1 => true,
            _ => return Err(Error::Integrity("recovery root provenance")),
        };
        let mut value = Self::new(upgrade, imported);
        value.staged = raw.byte()?;
        for (domain, archived) in value.domain.iter_mut().zip(&mut value.archived) {
            *domain = match raw.byte()? {
                0 => None,
                1 => Some(raw.id()?),
                _ => return Err(Error::Integrity("recovery root domain")),
            };
            *archived = raw.u64()?;
            if *domain == Some([0; 32]) || (domain.is_none() && *archived != 0) {
                return Err(Error::Integrity("recovery root archive binding"));
            }
        }
        Ok(value)
    }

    pub(super) fn active_scope(&self, slot: scoped_contacts::ScopedSlot) -> Option<Id> {
        self.domain[usize::from(slot.ordinal())]
    }

    pub(super) fn check(&self, root: &Root) -> Result<()> {
        let marker = &self.upgrade;
        if marker.source_generation == 0
            || marker.source_generation > root.generation
            || [marker.source_digest, marker.token].contains(&[0; 32])
            || root
                .contacts
                .as_ref()
                .and_then(|contacts| contacts.notifications_upgrade.as_ref())
                .is_none_or(|old| old.source_generation >= marker.source_generation)
        {
            return Err(Error::Integrity("recovery continuity anchor"));
        }
        let mut domains = BTreeSet::new();
        for (ordinal, domain) in self.domain.iter().enumerate() {
            if let Some(domain) = domain {
                let slot = scoped_contacts::ScopedSlot::from_ordinal(ordinal as u8)
                    .ok_or(Error::OwnerMismatch)?;
                root.context_id(slot.tag())?;
                if *domain == [0; 32] || !domains.insert(*domain) {
                    return Err(Error::Integrity("duplicate recovery active generation"));
                }
            }
        }
        Ok(())
    }
}
