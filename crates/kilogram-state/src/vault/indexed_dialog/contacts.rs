//! Account-owned relationship addresses. These values confer no wire authority.
//! The one repository authenticates the directory before resolving a ContextRef.
use super::{Error, Id, Result};
use serde::{Deserialize, Serialize};

pub const MAX_RELATIONSHIPS: usize = 4;
pub const MAX_CONTEXTS: usize = 2 * MAX_RELATIONSHIPS;
pub const CATALOGUE_CAP: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextRef {
    pub relationship: Id,
    pub context: Id,
}

pub fn relationship_id(invitation: Id, contexts: [Id; 2]) -> Result<Id> {
    if invitation == [0; 32] || contexts.contains(&[0; 32]) || contexts[0] == contexts[1] {
        return Err(Error::Bound("relationship identity"));
    }
    let mut hash = blake3::Hasher::new();
    hash.update(b"kilogram:relationship/v1\0");
    hash.update(&invitation);
    for context in contexts {
        hash.update(&context);
    }
    Ok(*hash.finalize().as_bytes())
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relationship {
    pub id: Id,
    pub invitation: Id,
    pub contexts: [Id; 2],
    /// Once bound this cannot be replaced by an invitation or a network hint.
    pub peer: Option<Peer>,
    pub active: bool,
    /// Root signing/install may have had a durable external effect. Such a
    /// slot cannot be cancelled/reused as though its contexts never existed.
    pub irreversible: bool,
    pub retired: bool,
    pub renewing:bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    pub account: Id,
    pub device: Id,
    pub certificate: Id,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Directory {
    pub relationships: Vec<Relationship>,
}

/// A checked directory result, never accepted as an unverified numeric IPC slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedContext {
    reference: ContextRef,
    ordinal: u8,
}
impl ResolvedContext {
    pub(super) fn scoped(reference: ContextRef, ordinal: u8) -> Self {
        Self { reference, ordinal }
    }

    pub fn reference(self) -> ContextRef {
        self.reference
    }
    pub fn ordinal(self) -> u8 {
        self.ordinal
    }
    pub fn pair_slot(self) -> usize {
        usize::from(self.ordinal) % 2
    }
}

impl Directory {
    pub fn validate(&self) -> Result<()> {
        if self.relationships.len() > MAX_RELATIONSHIPS {
            return Err(Error::Bound("relationship capacity"));
        }
        let mut contexts = std::collections::BTreeSet::new();
        let mut peers = std::collections::BTreeSet::new();
        let mut invitations = std::collections::BTreeSet::new();
        let mut pending = 0;
        for relation in &self.relationships {
            if relationship_id(relation.invitation, relation.contexts)? != relation.id
                || !invitations.insert(relation.invitation)
                || !relation.contexts.iter().all(|c| contexts.insert(*c))
            {
                return Err(Error::Integrity("relationship directory binding"));
            }
            if let Some(peer) = &relation.peer {
                if [peer.account, peer.device, peer.certificate].contains(&[0; 32])
                    || !peers.insert(peer.account)
                {
                    return Err(Error::Integrity("relationship peer binding"));
                }
            }
            if (relation.active || relation.irreversible) && relation.peer.is_none()
                || relation.active && (!relation.irreversible || relation.retired || relation.renewing)
                || relation.retired && !relation.irreversible
                || relation.renewing && (!relation.irreversible || relation.retired)
            {
                return Err(Error::Integrity("active relationship without peer"));
            }
            pending += usize::from(!relation.active && !relation.retired && !relation.renewing);
        }
        if pending > 1 {
            return Err(Error::Bound("one unresolved relationship"));
        }
        Ok(())
    }

    pub fn resolve(&self, reference: ContextRef) -> Result<ResolvedContext> {
        self.validate()?;
        let (pair, relation) = self
            .relationships
            .iter()
            .enumerate()
            .find(|(_, r)| r.id == reference.relationship)
            .ok_or(Error::OwnerMismatch)?;
        let local = relation
            .contexts
            .iter()
            .position(|c| *c == reference.context)
            .ok_or(Error::OwnerMismatch)?;
        let ordinal =
            u8::try_from(pair * 2 + local).map_err(|_| Error::Bound("context ordinal"))?;
        Ok(ResolvedContext { reference, ordinal })
    }

    pub fn context(&self, ordinal: u8) -> Result<ResolvedContext> {
        self.validate()?;
        let relation = self
            .relationships
            .get(usize::from(ordinal) / 2)
            .ok_or(Error::OwnerMismatch)?;
        self.resolve(ContextRef {
            relationship: relation.id,
            context: relation.contexts[usize::from(ordinal) % 2],
        })
    }

    pub fn append(&mut self, relationship: Relationship) -> Result<()> {
        let mut next = self.clone();
        next.relationships.push(relationship);
        next.validate()?;
        *self = next;
        Ok(())
    }

    pub fn contexts(&self) -> Result<Vec<Id>> {
        self.validate()?;
        Ok(self.relationships.iter().flat_map(|r| r.contexts).collect())
    }
}

/// Typed domains used by the local contacts layout. Legacy scopes retain their
/// exact old AAD; account and added-contact scopes cannot alias that domain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Scope {
    Legacy(u8),
    Account(u8),
    Contact {
        reference: ContextRef,
        namespace: u8,
    },
    ScopedContact {
        pair: Id,
        pair_incarnation: Id,
        wire: Id,
        namespace: u8,
        recovered_epoch: Option<Id>,
    },
}
impl Scope {
    pub(crate) fn prefix(self, incarnation: Id, account: Id, legacy: [Id; 2]) -> Result<Vec<u8>> {
        let label: &[u8] = match self {
            Self::Legacy(_) => b"kilogram:a3:v5\0",
            Self::Account(_) => b"kilogram:a3:contacts:account/v1\0",
            Self::Contact { .. } => b"kilogram:a3:contacts:context/v1\0",
            Self::ScopedContact { recovered_epoch: None, .. } => b"kilogram:a3:scoped-context/v1\0",
            Self::ScopedContact { recovered_epoch: Some(_), .. } => b"kilogram:a3:recovered-context/v1\0",
        };
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(label);
        out.extend_from_slice(&incarnation);
        match self {
            Self::Legacy(slot) if slot < 64 => {
                out.push(slot);
                out.extend_from_slice(&if slot < 48 {
                    legacy[usize::from(slot) / 24]
                } else {
                    account
                });
            }
            Self::Account(namespace) => {
                out.extend_from_slice(&account);
                out.push(namespace);
            }
            Self::ScopedContact { pair, pair_incarnation, wire, namespace, recovered_epoch } => {
                if [pair, pair_incarnation, wire].contains(&[0; 32]) || recovered_epoch == Some([0; 32]) {
                    return Err(Error::Bound("scoped contact crypto scope"));
                }
                out.extend_from_slice(&pair);
                out.extend_from_slice(&pair_incarnation);
                out.extend_from_slice(&wire);
                out.push(namespace);
                if let Some(epoch) = recovered_epoch { out.extend_from_slice(&epoch); }
            }
            Self::Contact {
                reference,
                namespace,
            } if namespace < 24 => {
                if reference.relationship == [0; 32] || reference.context == [0; 32] {
                    return Err(Error::Bound("contact crypto scope"));
                }
                out.extend_from_slice(&account);
                out.extend_from_slice(&reference.relationship);
                out.extend_from_slice(&reference.context);
                out.push(namespace);
            }
            _ => return Err(Error::Bound("local crypto scope")),
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn relation(n: u8, active: bool) -> Result<Relationship> {
        let contexts = [[n; 32], [n + 1; 32]];
        let invitation = [n + 2; 32];
        Ok(Relationship {
            id: relationship_id(invitation, contexts)?,
            invitation,
            contexts,
            peer: Some(Peer {
                account: [n + 3; 32],
                device: [n + 4; 32],
                certificate: [n + 5; 32],
            }),
            active,
            irreversible: active,
            retired: false,
            renewing:false,
        })
    }
    #[test]
    fn contacts_directory_preserves_scope_capacity_and_atomic_refusals() -> Result<()> {
        let mut directory = Directory::default();
        directory.validate()?;
        for n in [10, 30, 50, 70] {
            directory.append(relation(n, true)?)?;
        }
        for ordinal in 0..8 {
            let r = directory.context(ordinal)?;
            assert_eq!(directory.resolve(r.reference())?, r);
        }
        let before = directory.clone();
        assert!(directory.append(relation(90, true)?).is_err());
        assert_eq!(directory, before);
        let mut wrong = directory.context(0)?.reference();
        wrong.context = directory.context(2)?.reference().context;
        assert!(directory.resolve(wrong).is_err());
        let mut collision = before.clone();
        collision.relationships[1].contexts[0] = collision.relationships[0].contexts[0];
        assert!(collision.validate().is_err());
        let mut duplicate = before.clone();
        duplicate.relationships[1].peer = duplicate.relationships[0].peer.clone();
        assert!(duplicate.validate().is_err());
        let mut pending = Directory::default();
        pending.append(relation(10, false)?)?;
        assert!(pending.append(relation(30, false)?).is_err());
        assert_eq!(pending.relationships.len(), 1);
        Ok(())
    }
    #[test]
    fn contacts_typed_crypto_domains_keep_legacy_bytes_and_refuse_aliases() -> Result<()> {
        let incarnation = [1; 32];
        let account = [2; 32];
        let contexts = [[3; 32], [4; 32]];
        for slot in 0..64 {
            let mut expected = b"kilogram:a3:v5\0".to_vec();
            expected.extend(incarnation);
            expected.push(slot);
            expected.extend(if slot < 48 {
                contexts[usize::from(slot) / 24]
            } else {
                account
            });
            assert_eq!(
                Scope::Legacy(slot).prefix(incarnation, account, contexts)?,
                expected
            );
        }
        let a = relation(10, true)?;
        let b = relation(30, true)?;
        let a = Scope::Contact {
            reference: ContextRef {
                relationship: a.id,
                context: a.contexts[0],
            },
            namespace: 0,
        };
        let b = Scope::Contact {
            reference: ContextRef {
                relationship: b.id,
                context: b.contexts[0],
            },
            namespace: 0,
        };
        assert_ne!(
            a.prefix(incarnation, account, contexts)?,
            b.prefix(incarnation, account, contexts)?
        );
        assert_ne!(
            a.prefix(incarnation, account, contexts)?,
            Scope::Account(0).prefix(incarnation, account, contexts)?
        );
        assert_ne!(
            a.prefix(incarnation, account, contexts)?,
            Scope::Legacy(0).prefix(incarnation, account, contexts)?
        );
        Ok(())
    }

    #[test]
    fn contacts_legacy_root_refuses_extended_credit_instead_of_discarding_it() -> Result<()> {
        use super::super::*;
        let directory = tempfile::tempdir()?;
        let mut store = IndexedDialogVault::create(
            crate::StateDirectoryLock::acquire(directory.path())?,
            CreationClaim {
                account: [1; 32],
                claim: [2; 32],
                signing_secret: zeroize::Zeroizing::new([3; 32]),
                encryption_secret: zeroize::Zeroizing::new([4; 32]),
                contexts: [[5; 32], [6; 32]],
            },
            Config::default(),
        )?;
        store.root.check()?;
        store.root.roots[0].used[2] = 1;
        assert!(matches!(
            store.root.check(),
            Err(Error::Integrity("contacts accounting in legacy layout"))
        ));
        drop(store);
        // The rejected in-memory mutation never altered the committed legacy root.
        let reopened = IndexedDialogVault::open(
            crate::StateDirectoryLock::acquire(directory.path())?,
            ExpectedOwner {
                account: [1; 32],
                claim: [2; 32],
            },
            Config::default(),
        )?;
        reopened.root.check()?;
        assert!(!reopened.root.roots[0].extended());
        Ok(())
    }
}
