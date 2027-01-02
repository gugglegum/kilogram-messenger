//! Offline account prototype. No disk, network or platform credential store.
//! A verified roster does not by itself establish freshness. Pin the owner and
//! reconcile checkpoints with live devices before admitting an imported profile.
use super::{AccountId, AccountRecoveryPhrase, account_root_identity_from_phrase};
use crate::{DeviceId, DeviceIdentity, IdentityError};
use bip39::Mnemonic;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroizing;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid key, phrase or signature")]
    Identity(#[from] IdentityError),
    #[error("invalid signed record")]
    Record(#[from] postcard::Error),
    #[error("wrong account, device or operation")]
    Binding,
    #[error("unverified authority or conflicting device grant")]
    Authority,
    #[error("missing, stale or conflicting checkpoint")]
    Checkpoint,
}
type Result<T> = std::result::Result<T, Error>;
type Digest = [u8; 32];

fn encoded<T: Serialize>(purpose: &str, fields: &T) -> Result<Vec<u8>> {
    Ok(postcard::to_allocvec(&(
        "kilogram.account.devices.ed25519.v1",
        purpose,
        fields,
    ))?)
}

fn entropy() -> Result<Zeroizing<Digest>> {
    let mut random = Zeroizing::new([0; 32]);
    getrandom::fill(&mut *random).map_err(IdentityError::SecureRandom)?;
    Ok(random)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Head {
    pub owner: AccountId,
    pub revision: u64,
    pub digest: Digest,
}

/// Includes additions between owner checkpoints. A digest sent by the same
/// untrusted archive as the events is not an independent freshness witness.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct View {
    pub head: Head,
    pub digest: Digest,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Issuer {
    Owner,
    Device(DeviceId),
}

/// A fresh device proves possession of its own key. The challenge is scoped
/// to the pairing transcript obtained independently by the two participants.
#[derive(Clone, Serialize, Deserialize)]
pub struct Request {
    head: Head,
    device: DeviceId,
    challenge: Digest,
    proof: Vec<u8>,
}
impl Request {
    pub fn new(head: Head, device: &DeviceIdentity, challenge: Digest) -> Result<Self> {
        let id = device.device_id();
        let data = encoded("request", &(head, id, challenge))?;
        Ok(Self {
            head,
            device: id,
            challenge,
            proof: device.sign(&data).to_vec(),
        })
    }
    pub fn device(&self) -> DeviceId {
        self.device
    }
    fn check(&self) -> Result<()> {
        self.device.verify(
            &encoded("request", &(self.head, self.device, self.challenge))?,
            &self.proof,
        )?;
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Grant {
    issuer: Issuer,
    request: Request,
    signature: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Change {
    parent: Head,
    // Preserve the original issuer for display. The owner now independently
    // endorses these particular keys. No implicit approval of descendants.
    keep: BTreeMap<DeviceId, Issuer>,
    blocked: BTreeSet<DeviceId>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    change: Change,
    signature: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Added,
    Known,
    NeedsConfirmation,
}

/// Construct only from a pinned public identity and verified events. Never
/// deserialize an untrusted table of active devices directly into this type.
#[derive(Clone)]
pub struct Roster {
    head: Head,
    active: BTreeMap<DeviceId, Issuer>,
    blocked: BTreeSet<DeviceId>,
}

impl Roster {
    /// Start verification from the beginning of a known owner's log.
    /// This alone never authorizes a device.
    pub fn genesis(owner: AccountId) -> Result<Self> {
        let digest = *blake3::hash(&encoded("genesis", &owner)?).as_bytes();
        Ok(Self {
            head: Head {
                owner,
                revision: 0,
                digest,
            },
            active: BTreeMap::new(),
            blocked: BTreeSet::new(),
        })
    }

    /// The caller displays and confirms the words once, then drops them.
    /// Neither the roster nor the device grant contains the recovery secret.
    pub fn create(first: &DeviceIdentity) -> Result<(AccountRecoveryPhrase, Self, Grant)> {
        let random = entropy()?;
        let words = Mnemonic::from_entropy(random.as_ref()).map_err(|_| Error::Binding)?;
        let phrase = AccountRecoveryPhrase(Zeroizing::new(words.to_string()));
        let mut roster = Self::genesis(phrase.account_id()?)?;
        let challenge = *entropy()?;
        let req = Request::new(roster.head, first, challenge)?;
        let grant = roster.approve_with_words(&phrase, req, challenge)?;
        roster.admit(&grant)?;
        Ok((phrase, roster, grant))
    }

    pub fn head(&self) -> Head {
        self.head
    }
    pub fn view(&self) -> Result<View> {
        let digest =
            *blake3::hash(&encoded("view", &(self.head, &self.active, &self.blocked))?).as_bytes();
        Ok(View {
            head: self.head,
            digest,
        })
    }
    pub fn issuer(&self, device: DeviceId) -> Option<Issuer> {
        self.active.get(&device).copied()
    }

    fn validate_request(&self, req: &Request, challenge: Digest) -> Result<()> {
        if req.head != self.head
            || req.challenge != challenge
            || self.blocked.contains(&req.device)
            || self.active.contains_key(&req.device)
        {
            return Err(Error::Binding);
        }
        req.check()
    }

    /// Call only after explicit approval on the authorizing device.
    pub fn approve(
        &self,
        signer: &DeviceIdentity,
        request: Request,
        challenge: Digest,
    ) -> Result<Grant> {
        self.validate_request(&request, challenge)?;
        if !self.active.contains_key(&signer.device_id()) {
            return Err(Error::Authority);
        }
        let issuer = Issuer::Device(signer.device_id());
        let signature = signer
            .sign(&encoded("grant", &(issuer, &request))?)
            .to_vec();
        Ok(Grant {
            issuer,
            request,
            signature,
        })
    }

    pub fn approve_with_words(
        &self,
        words: &AccountRecoveryPhrase,
        request: Request,
        challenge: Digest,
    ) -> Result<Grant> {
        self.validate_request(&request, challenge)?;
        let root = account_root_identity_from_phrase(words)?;
        if root.account_id() != self.head.owner {
            return Err(Error::Binding);
        }
        let issuer = Issuer::Owner;
        let signature = root.sign(&encoded("grant", &(issuer, &request))?).to_vec();
        Ok(Grant {
            issuer,
            request,
            signature,
        })
    }

    pub fn admit(&mut self, grant: &Grant) -> Result<Admission> {
        let req = &grant.request;
        if req.head.owner != self.head.owner || self.blocked.contains(&req.device) {
            return Err(Error::Binding);
        }
        req.check()?;
        let msg = encoded("grant", &(grant.issuer, req))?;
        match grant.issuer {
            Issuer::Owner => self.head.owner.verify(&msg, &grant.signature)?,
            Issuer::Device(id) => id.verify(&msg, &grant.signature)?,
        }
        // A signature made under an old roster must not resurrect access.
        if req.head != self.head {
            if req.head.revision < self.head.revision {
                return Ok(if self.issuer(req.device) == Some(grant.issuer) {
                    Admission::Known
                } else {
                    Admission::NeedsConfirmation
                });
            }
            return Err(Error::Checkpoint);
        }
        if let Issuer::Device(parent) = grant.issuer
            && (!self.active.contains_key(&parent) || parent == req.device)
        {
            return Err(Error::Authority);
        }
        if let Some(prior) = self.issuer(req.device) {
            return if prior == grant.issuer {
                Ok(Admission::Known)
            } else {
                Err(Error::Authority)
            };
        }
        self.active.insert(req.device, grant.issuer);
        Ok(Admission::Added)
    }

    /// Owner-only operation. The UI must show both sets before approval.
    pub fn revoke(
        &self,
        words: &AccountRecoveryPhrase,
        current: &DeviceIdentity,
        remove: &BTreeSet<DeviceId>,
    ) -> Result<Checkpoint> {
        if remove.is_empty()
            || remove.contains(&current.device_id())
            || !self.active.contains_key(&current.device_id())
            || !remove.iter().all(|id| self.active.contains_key(id))
        {
            return Err(Error::Authority);
        }
        let root = account_root_identity_from_phrase(words)?;
        if root.account_id() != self.head.owner {
            return Err(Error::Binding);
        }
        let mut keep = self.active.clone();
        keep.retain(|id, _| !remove.contains(id));
        let change = Change {
            parent: self.head,
            keep,
            blocked: self.blocked.union(remove).copied().collect(),
        };
        let signature = root.sign(&encoded("checkpoint", &change)?).to_vec();
        Ok(Checkpoint { change, signature })
    }

    pub fn advance(&mut self, record: &Checkpoint) -> Result<()> {
        let next = &record.change;
        if next.parent != self.head
            || next.keep.is_empty()
            || !self.blocked.is_subset(&next.blocked)
            || next.keep.keys().any(|key| next.blocked.contains(key))
        {
            return Err(Error::Checkpoint);
        }
        let bytes = encoded("checkpoint", next)?;
        self.head.owner.verify(&bytes, &record.signature)?;
        let revision = self.head.revision.checked_add(1).ok_or(Error::Checkpoint)?;
        self.head = Head {
            owner: self.head.owner,
            revision,
            digest: *blake3::hash(&bytes).as_bytes(),
        };
        self.active = next.keep.clone();
        self.blocked = next.blocked.clone();
        Ok(())
    }

    /// Apply a contiguous catch-up only when it ends exactly at the independently
    /// confirmed view. Grants follow the last checkpoint, parents first.
    /// Keep live state untouched on gaps, omitted grants or forks.
    pub fn catch_up(
        &mut self,
        updates: &[Checkpoint],
        grants: &[Grant],
        confirmed: View,
    ) -> Result<()> {
        let mut trial = self.clone();
        for update in updates {
            trial.advance(update)?;
        }
        for grant in grants {
            if trial.admit(grant)? == Admission::NeedsConfirmation {
                return Err(Error::Checkpoint);
            }
        }
        if trial.view()? != confirmed {
            return Err(Error::Checkpoint);
        }
        *self = trial;
        Ok(())
    }
}

/// The database stamp covers the atomic session generation, send cursors and
/// roster. Only a separate, local witness can decide whether a folder is current.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub device: DeviceId,
    pub view: View,
    pub database: Digest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalWitness {
    Absent,
    InUseOrInterrupted,
    Closed(Stamp),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Startup {
    /// Acquire the exclusive lease and durably mark the witness dirty before use.
    Current,
    /// Reconcile authority, use a fresh device and sessions, recover history only.
    Import,
    /// Never auto-repair a conflicting chain or an inactive device.
    Suspended,
}

impl Roster {
    /// Preflight only. Assumes the caller has acquired the process lock and
    /// loaded the witness independently of the portable folder.
    pub fn startup(&self, stamp: Stamp, witness: LocalWitness) -> Result<Startup> {
        let view = self.view()?;
        if stamp.view != view || self.issuer(stamp.device).is_none() {
            return Ok(Startup::Suspended);
        }
        let LocalWitness::Closed(last) = witness else {
            return Ok(Startup::Import);
        };
        if last.device != stamp.device
            || last.view.head.owner != view.head.owner
            || (last.view.head.revision == view.head.revision && last.view.head != view.head)
        {
            return Ok(Startup::Suspended);
        }
        Ok(if last == stamp {
            Startup::Current
        } else {
            Startup::Import
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn device() -> Result<DeviceIdentity> {
        Ok(DeviceIdentity::generate()?)
    }
    fn request(roster: &Roster, new: &DeviceIdentity) -> Result<Request> {
        Request::new(roster.head(), new, [3; 32])
    }
    fn link(roster: &mut Roster, issuer: &DeviceIdentity, new: &DeviceIdentity) -> Result<Grant> {
        let grant = roster.approve(issuer, request(roster, new)?, [3; 32])?;
        assert_eq!(roster.admit(&grant)?, Admission::Added);
        Ok(grant)
    }
    fn roundtrip<T: Serialize + serde::de::DeserializeOwned>(event: &T) -> Result<T> {
        Ok(postcard::from_bytes(&postcard::to_allocvec(event)?)?)
    }

    #[test]
    fn concurrent_additions_converge_and_modified_revocation_fails() -> Result<()> {
        let phone = device()?;
        let (words, mut left, _) = Roster::create(&phone)?;
        let mut right = left.clone();
        let laptop = device()?;
        let tablet = device()?;
        let a = link(&mut left, &phone, &laptop)?;
        let b = link(&mut right, &phone, &tablet)?;
        left.admit(&b)?;
        right.admit(&a)?;
        assert_eq!(left.view()?, right.view()?);
        let mut both = left.revoke(
            &words,
            &phone,
            &BTreeSet::from([laptop.device_id(), tablet.device_id()]),
        )?;
        left.advance(&both)?;
        assert_eq!(left.issuer(laptop.device_id()), None);
        assert_eq!(left.issuer(tablet.device_id()), None);
        let before = right.view()?;
        both.change.blocked.remove(&tablet.device_id());
        assert!(right.advance(&both).is_err());
        assert_eq!(right.view()?, before);
        Ok(())
    }

    #[test]
    fn words_rebuild_identity_and_allow_fresh_device_without_disabling_existing_ones() -> Result<()>
    {
        let phone = device()?;
        let (words, mut roster, first) = Roster::create(&phone)?;
        assert_eq!(words.expose_secret().split_whitespace().count(), 24);
        assert_eq!(format!("{words:?}"), "AccountRecoveryPhrase([REDACTED])");
        let restored = AccountRecoveryPhrase::parse(words.expose_secret())?;
        drop(words);
        let mut replica = Roster::genesis(restored.account_id()?)?;
        assert_eq!(replica.admit(&roundtrip(&first)?)?, Admission::Added);
        let pc = device()?;
        let grant = roster.approve_with_words(&restored, request(&roster, &pc)?, [3; 32])?;
        roster.admit(&grant)?;
        replica.catch_up(&[], &[roundtrip(&grant)?], roster.view()?)?;
        assert_eq!(replica.issuer(pc.device_id()), Some(Issuer::Owner));
        assert_eq!(replica.issuer(phone.device_id()), Some(Issuer::Owner));
        assert_eq!(replica.admit(&grant)?, Admission::Known);
        Ok(())
    }

    #[test]
    fn pairing_checks_challenge_possession_account_and_active_signer() -> Result<()> {
        let phone = device()?;
        let (_, mut roster, _) = Roster::create(&phone)?;
        let pc = device()?;
        let req: Request = roundtrip(&request(&roster, &pc)?)?;
        let stranger = device()?;
        let (other_words, mut other, _) = Roster::create(&stranger)?;
        assert!(roster.approve(&phone, req.clone(), [9; 32]).is_err());
        assert!(roster.approve(&stranger, req.clone(), [3; 32]).is_err());
        assert!(
            roster
                .approve_with_words(&other_words, req.clone(), [3; 32])
                .is_err()
        );
        let mut bad = req.clone();
        bad.proof[0] ^= 1;
        assert!(roster.approve(&phone, bad, [3; 32]).is_err());
        let mut grant = roster.approve(&phone, req, [3; 32])?;
        assert!(other.admit(&grant).is_err());
        grant.signature[0] ^= 1;
        assert!(roster.admit(&grant).is_err());
        assert_eq!(roster.issuer(pc.device_id()), None);
        Ok(())
    }

    #[test]
    fn revoke_only_selected_device_and_quarantine_late_child() -> Result<()> {
        let phone = device()?;
        let (words, mut roster, first) = Roster::create(&phone)?;
        let pc = device()?;
        let known = link(&mut roster, &phone, &pc)?;
        let late = device()?;
        let late_grant = roster.approve(&phone, request(&roster, &late)?, [3; 32])?;
        let lost = BTreeSet::from([phone.device_id()]);
        let (wrong, _, _) = Roster::create(&device()?)?;
        assert!(roster.revoke(&wrong, &pc, &lost).is_err());
        assert!(roster.revoke(&words, &phone, &lost).is_err());
        let revoke = roster.revoke(&words, &pc, &lost)?;
        roster.advance(&roundtrip(&revoke)?)?;
        assert_eq!(roster.issuer(phone.device_id()), None);
        assert_eq!(
            roster.issuer(pc.device_id()),
            Some(Issuer::Device(phone.device_id()))
        );
        assert_eq!(roster.admit(&known)?, Admission::Known);
        assert_eq!(roster.admit(&late_grant)?, Admission::NeedsConfirmation);
        assert_eq!(roster.issuer(late.device_id()), None);
        assert!(
            roster
                .approve(&phone, request(&roster, &late)?, [3; 32])
                .is_err()
        );
        assert!(roster.admit(&first).is_err());
        assert!(
            roster
                .approve_with_words(&words, request(&roster, &phone)?, [3; 32])
                .is_err()
        );
        link(&mut roster, &pc, &late)?;
        Ok(())
    }

    #[test]
    fn catch_up_rejects_missing_grants_gaps_and_forks_without_partial_application() -> Result<()> {
        let phone = device()?;
        let (words, mut live, _) = Roster::create(&phone)?;
        let pc = device()?;
        let tablet = device()?;
        let mut stale = live.clone();
        let old = stale.view()?;
        let pc_grant = link(&mut live, &phone, &pc)?;
        let tablet_grant = link(&mut live, &pc, &tablet)?;
        assert!(
            stale
                .catch_up(&[], &[tablet_grant, pc_grant], live.view()?)
                .is_err()
        );
        let first = live.revoke(&words, &pc, &BTreeSet::from([phone.device_id()]))?;
        let fork = live.revoke(&words, &pc, &BTreeSet::from([tablet.device_id()]))?;
        live.advance(&first)?;
        assert!(live.advance(&fork).is_err());
        let second = live.revoke(&words, &pc, &BTreeSet::from([tablet.device_id()]))?;
        live.advance(&second)?;
        let new_grant = link(&mut live, &pc, &device()?)?;
        let current = live.view()?;
        assert!(
            stale
                .catch_up(&[fork, second.clone()], &[], current)
                .is_err()
        );
        assert!(
            stale
                .catch_up(std::slice::from_ref(&second), &[], current)
                .is_err()
        );
        let chain = [first, second];
        assert!(stale.catch_up(&chain, &[], current).is_err());
        assert_eq!(stale.view()?, old);
        stale.catch_up(&chain, &[new_grant], current)?;
        assert_eq!(stale.view()?, current);
        assert!(stale.catch_up(&[], &[], old).is_err());
        assert_eq!(stale.view()?, current);
        Ok(())
    }

    #[test]
    fn sequential_copy_same_roster_cannot_reuse_old_session_stamp() -> Result<()> {
        let pc = device()?;
        let (_, roster, _) = Roster::create(&pc)?;
        let stamp = Stamp {
            device: pc.device_id(),
            view: roster.view()?,
            database: [1; 32],
        };
        let old = Stamp {
            database: [0; 32],
            ..stamp
        };
        let witness = LocalWitness::Closed(stamp);
        assert_eq!(roster.startup(stamp, witness)?, Startup::Current);
        assert_eq!(roster.startup(old, witness)?, Startup::Import);
        assert_eq!(
            roster.startup(stamp, LocalWitness::Absent)?,
            Startup::Import
        );
        assert_eq!(
            roster.startup(stamp, LocalWitness::InUseOrInterrupted)?,
            Startup::Import
        );
        let mut fork = stamp;
        fork.view.head.digest[0] ^= 1;
        assert_eq!(
            roster.startup(stamp, LocalWitness::Closed(fork))?,
            Startup::Suspended
        );
        let unknown = Stamp {
            device: device()?.device_id(),
            ..stamp
        };
        assert_eq!(
            roster.startup(unknown, LocalWitness::Closed(unknown))?,
            Startup::Suspended
        );
        Ok(())
    }
}
