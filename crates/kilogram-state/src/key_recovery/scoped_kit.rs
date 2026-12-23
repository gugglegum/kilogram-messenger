//! A sealed companion and its independently kept witnesses. Verification
//! yields metadata for comparison. Granting a signer is a separate Owner act.
use super::{MAX_RECOVERY_PACKAGE_BYTES, ScopedRecoveryCompanion, StateError};
use kilogram_identity::{
    AccountId, AccountRecoveryPhrase, AccountRootRecoveryPackage, AccountRootRecoveryWitness,
    AccountRootState, DeviceCapability, DeviceCertificate, DeviceId, IdentityError,
    ScopedAuthorityNonce, ScopedCatalogueWitness, ScopedRecoveryWitness, verify_device_authorization_with_snapshot,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use zeroize::Zeroizing;

const PACKAGE_MARKER: &[u8] = b"KILOGRAM-SCOPE-BUNDLE1\0";
const CATALOGUE_PACKAGE_MARKER: &[u8] = b"KILOGRAM-SCOPE-BUNDLE2\0";
const WITNESS_MARKER: &[u8] = b"KILOGRAM-SCOPE-WITNESSES1\0";
const LEGACY_BUNDLE_CAP: usize = 2 * MAX_RECOVERY_PACKAGE_BYTES;
pub const SCOPED_BUNDLE_CAP: usize = 224 * 1024;
pub const SCOPED_WITNESS_CAP: usize = 16 * 1024;
pub const SCOPED_RECOVERY_PRIOR_CAP: usize = 4;

#[derive(thiserror::Error, Debug)]
pub enum ScopedRecoveryKitError {
    #[error("Scoped recovery kit is invalid or does not match the retained checkpoint")]
    Invalid,
    #[error("A newer recovery checkpoint is already known")]
    Older,
    #[error("The known recovery checkpoints disagree")]
    Conflict,
    #[error("The exact signed earlier recovery package is required")]
    MissingSnapshot,
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error(transparent)]
    Recovery(#[from] StateError),
    #[error("Scoped recovery record encoding")]
    Encoding(#[from] postcard::Error),
}

type Result<T> = std::result::Result<T, ScopedRecoveryKitError>;

#[derive(Serialize, Deserialize)]
struct ProtectedPackage {
    root: Vec<u8>,
    companion: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct Witnesses {
    root: Vec<u8>,
    scoped: Vec<u8>,
}

pub struct ScopedRecoveryFiles {
    pub package: Vec<u8>,
    pub independent_witnesses: Vec<u8>,
    pub revision: u64,
}

/// An independent earlier confirmation, with its corresponding package
/// when available. Earlier companion passwords are not required.
pub struct KnownScopedRecovery<'a> {
    pub witnesses: &'a [u8],
    pub package: Option<&'a [u8]>,
}

struct CheckedPublication {
    root: AccountRootRecoveryWitness,
    revision: u64,
    companion_digest: [u8; 32],
    package: Option<AccountRootRecoveryPackage>,
}

impl CheckedPublication {
    fn read(proof: &[u8], raw: Option<&ProtectedPackage>) -> Result<Self> {
        let proof: Witnesses = decode(WITNESS_MARKER, proof, SCOPED_WITNESS_CAP)?;
        let root = AccountRootRecoveryWitness::decode_and_verify(&proof.root)?;
        if root.encode()? != proof.root {
            return Err(ScopedRecoveryKitError::Invalid);
        }
        let catalogue_witness = ScopedCatalogueWitness::recognizes(&proof.scoped);
        if raw.is_some_and(|raw| {
            ScopedRecoveryCompanion::is_catalogue_envelope(&raw.companion) != catalogue_witness
        }) {
            return Err(ScopedRecoveryKitError::Invalid);
        }
        let package = raw
            .map(|raw| {
                let package = AccountRootRecoveryPackage::decode_and_verify(&raw.root)?;
                if package.encode()? != raw.root {
                    return Err(ScopedRecoveryKitError::Invalid);
                }
                root.verify_package(&package)?;
                Ok(package)
            })
            .transpose()?;
        let (revision, companion_digest) = if catalogue_witness {
            ScopedCatalogueWitness::decode(&proof.scoped)?.publication(&root, package.as_ref())?
        } else {
            ScopedRecoveryWitness::decode(&proof.scoped)?.publication(&root)?
        };
        if raw.is_some_and(|raw| companion_digest != *blake3::hash(&raw.companion).as_bytes()) {
            return Err(ScopedRecoveryKitError::Invalid);
        }
        Ok(Self {
            root,
            revision,
            companion_digest,
            package,
        })
    }

    fn continues(&self, known: &Self) -> Result<()> {
        if self.root.account_id() != known.root.account_id() {
            return Err(ScopedRecoveryKitError::Conflict);
        }
        if self.revision < known.revision
            || self.root.authority_revision() < known.root.authority_revision()
        {
            return Err(ScopedRecoveryKitError::Older);
        }
        if self.revision == known.revision && self.companion_digest != known.companion_digest {
            return Err(ScopedRecoveryKitError::Conflict);
        }
        if self.root.package_id() == known.root.package_id() {
            return Ok(());
        }
        if self.revision == known.revision {
            return Err(ScopedRecoveryKitError::Conflict);
        }
        let newer = self
            .package
            .as_ref()
            .ok_or(ScopedRecoveryKitError::MissingSnapshot)?;
        let older = known
            .package
            .as_ref()
            .ok_or(ScopedRecoveryKitError::MissingSnapshot)?;
        continues_root(newer, older)
    }
}

fn continues_root(
    newer: &AccountRootRecoveryPackage,
    older: &AccountRootRecoveryPackage,
) -> Result<()> {
    if newer.account_id() != older.account_id() {
        return Err(ScopedRecoveryKitError::Conflict);
    }
    if newer.authority_revision() < older.authority_revision() {
        return Err(ScopedRecoveryKitError::Older);
    }
    let old_revocations = older.authority_snapshot().revocations();
    let new_revocations = newer.authority_snapshot().revocations();
    if newer.authority_revision() == older.authority_revision()
        && (newer.authority_snapshot() != older.authority_snapshot()
            || newer.device_list() != older.device_list())
    {
        return Err(ScopedRecoveryKitError::Conflict);
    }
    if !old_revocations
        .iter()
        .all(|item| new_revocations.contains(item))
    {
        return Err(ScopedRecoveryKitError::Conflict);
    }
    for certificate in older.device_list().devices() {
        let device = certificate.device_id();
        let replacement = newer
            .device_list()
            .devices()
            .iter()
            .find(|c| c.device_id() == device);
        let revoked = new_revocations.iter().any(|r| r.device_id() == device);
        if !matches!(replacement, Some(current) if current == certificate)
            && !(replacement.is_none() && revoked)
        {
            return Err(ScopedRecoveryKitError::Conflict);
        }
    }
    for known in older.conversation_memberships() {
        let current = newer
            .conversation_memberships()
            .iter()
            .find(|current| current.conversation_id() == known.conversation_id())
            .ok_or(ScopedRecoveryKitError::Conflict)?;
        if current.revision() < known.revision() {
            return Err(ScopedRecoveryKitError::Older);
        }
        if (current.revision() == known.revision() && current != known)
            || !known
                .members()
                .iter()
                .all(|member| current.members().contains(member))
        {
            return Err(ScopedRecoveryKitError::Conflict);
        }
    }
    if newer != older
        && newer.authority_revision() == older.authority_revision()
        && newer.conversation_memberships() == older.conversation_memberships()
    {
        return Err(ScopedRecoveryKitError::Conflict);
    }
    Ok(())
}

fn encode(marker: &[u8], data: &impl Serialize, cap: usize) -> Result<Vec<u8>> {
    let payload = postcard::to_allocvec(data)?;
    if marker.len() + payload.len() > cap {
        return Err(ScopedRecoveryKitError::Invalid);
    }
    Ok([marker, payload.as_slice()].concat())
}

fn decode<T: for<'a> Deserialize<'a> + Serialize>(marker: &[u8], raw: &[u8], cap: usize) -> Result<T> {
    if raw.len() > cap {
        return Err(ScopedRecoveryKitError::Invalid);
    }
    let payload = raw
        .strip_prefix(marker)
        .ok_or(ScopedRecoveryKitError::Invalid)?;
    let record = postcard::from_bytes(payload)?;
    if postcard::to_allocvec(&record)? != payload {
        return Err(ScopedRecoveryKitError::Invalid);
    }
    Ok(record)
}

fn decode_package(raw: &[u8]) -> Result<ProtectedPackage> {
    let catalogue = raw.starts_with(CATALOGUE_PACKAGE_MARKER);
    let record: ProtectedPackage = if catalogue {
        decode(CATALOGUE_PACKAGE_MARKER, raw, SCOPED_BUNDLE_CAP)?
    } else {
        decode(PACKAGE_MARKER, raw, LEGACY_BUNDLE_CAP)?
    };
    if catalogue != ScopedRecoveryCompanion::is_catalogue_envelope(&record.companion) {
        return Err(ScopedRecoveryKitError::Invalid);
    }
    Ok(record)
}

impl ScopedRecoveryFiles {
    pub fn capture(
        root: &AccountRootState,
        authorized: &DeviceCertificate,
        metadata: &ScopedRecoveryCompanion,
        passphrase: &[u8],
    ) -> Result<Self> {
        verify_device_authorization_with_snapshot(
            root.account_id(),
            authorized,
            &root.authority_snapshot()?,
            &DeviceCapability::MESSAGING,
        )?;
        let (package, root_witness) = root.export_recovery()?;
        let protected = metadata.seal(package.package_id()?, passphrase)?;
        let revision = metadata.revision();
        let digest = *blake3::hash(&protected).as_bytes();
        let (scoped, verified_revision) = if metadata.catalogue().is_some() {
            let witness = root.witness_scoped_catalogue(&package, revision, digest)?;
            let (verified_revision, verified_digest) = witness.publication(&root_witness, Some(&package))?;
            if digest != verified_digest {
                return Err(ScopedRecoveryKitError::Invalid);
            }
            (witness.encode()?, verified_revision)
        } else {
            let witness = root.witness_scoped_recovery(&package, revision, digest)?;
            let verified_revision = witness.verify_bundle(&package, &root_witness, &protected, None)?;
            (witness.encode()?, verified_revision)
        };
        if revision != verified_revision {
            return Err(ScopedRecoveryKitError::Invalid);
        }
        verify_device_authorization_with_snapshot(
            root.account_id(),
            authorized,
            &root.authority_snapshot()?,
            &DeviceCapability::MESSAGING,
        )?;
        let (marker, cap) = if metadata.catalogue().is_some() {
            (CATALOGUE_PACKAGE_MARKER, SCOPED_BUNDLE_CAP)
        } else {
            (PACKAGE_MARKER, LEGACY_BUNDLE_CAP)
        };
        Ok(Self {
            package: encode(
                marker,
                &ProtectedPackage {
                    root: package.encode()?,
                    companion: protected,
                },
                cap,
            )?,
            independent_witnesses: encode(
                WITNESS_MARKER,
                &Witnesses {
                    root: root_witness.encode()?,
                    scoped,
                },
                SCOPED_WITNESS_CAP,
            )?,
            revision,
        })
    }

    pub fn verify(
        raw: &[u8],
        proof: &[u8],
        known: Option<&[u8]>,
        passphrase: &[u8],
    ) -> Result<VerifiedScopedRecovery> {
        let stored = decode_package(raw)?;
        let checked = CheckedPublication::read(proof, Some(&stored))?;
        if let Some(prior) = known {
            checked.continues(&CheckedPublication::read(prior, None)?)?;
        }
        Self::open(checked, &stored, passphrase)
    }

    /// Validate all supplied signed evidence before opening the candidate.
    /// Two earlier states that contradict each other cannot be reconciled
    /// by choosing a candidate with larger numbers.
    pub fn inspect(
        raw: &[u8],
        proof: &[u8],
        known: &[KnownScopedRecovery<'_>],
    ) -> Result<ScopedRecoveryInspection> {
        if known.len() > SCOPED_RECOVERY_PRIOR_CAP {
            return Err(ScopedRecoveryKitError::Invalid);
        }
        let stored = decode_package(raw)?;
        let candidate = CheckedPublication::read(proof, Some(&stored))?;
        let mut earlier: Vec<CheckedPublication> = Vec::new();
        for item in known {
            let package = item.package.map(decode_package).transpose()?;
            let mut checked = CheckedPublication::read(item.witnesses, package.as_ref())?;
            if checked.package.is_none() && checked.root.package_id() == candidate.root.package_id()
            {
                checked.package.clone_from(&candidate.package);
            }
            earlier.push(checked);
        }
        // A shared Root package is the same signed snapshot even if cited
        // by several independently saved publications.
        for index in 0..earlier.len() {
            if earlier[index].package.is_none() {
                earlier[index].package = earlier
                    .iter()
                    .find(|item| {
                        item.root.package_id() == earlier[index].root.package_id()
                            && item.package.is_some()
                    })
                    .and_then(|item| item.package.clone());
            }
        }
        for (index, item) in earlier.iter().enumerate() {
            for other in &earlier[..index] {
                if item.revision >= other.revision {
                    item.continues(other)?;
                } else {
                    other.continues(item)?;
                }
            }
            candidate.continues(item)?;
        }
        Ok(ScopedRecoveryInspection {
            candidate,
            stored,
            earlier,
        })
    }

    fn open(
        checked: CheckedPublication,
        stored: &ProtectedPackage,
        passphrase: &[u8],
    ) -> Result<VerifiedScopedRecovery> {
        let package = checked
            .package
            .ok_or(ScopedRecoveryKitError::MissingSnapshot)?;
        let metadata = ScopedRecoveryCompanion::open(
            &stored.companion,
            *checked.root.package_id(),
            checked.revision,
            passphrase,
        )?;
        Ok(VerifiedScopedRecovery {
            package,
            root_witness: checked.root,
            metadata,
        })
    }
}

pub struct ScopedRecoveryInspection {
    candidate: CheckedPublication,
    stored: ProtectedPackage,
    earlier: Vec<CheckedPublication>,
}

impl ScopedRecoveryInspection {
    pub fn account_id(&self) -> AccountId {
        self.candidate.root.account_id()
    }
    pub fn publication(&self) -> u64 {
        self.candidate.revision
    }
    pub fn authority_revision(&self) -> u64 {
        self.candidate.root.authority_revision()
    }
    pub fn package_id(&self) -> [u8; 32] {
        *self.candidate.root.package_id()
    }

    /// Compare to the actual signed Root checkpoint retained after a
    /// replacement. The number in that record is only a publication floor.
    pub fn check_replacement_floor(
        &self,
        package: &[u8],
        witness: &[u8],
        publication: u64,
    ) -> Result<()> {
        let known = AccountRootRecoveryPackage::decode_and_verify(package)?;
        AccountRootRecoveryWitness::decode_and_verify(witness)?.verify_package(&known)?;
        if self.publication() <= publication {
            return Err(ScopedRecoveryKitError::Older);
        }
        continues_root(
            self.candidate
                .package
                .as_ref()
                .ok_or(ScopedRecoveryKitError::MissingSnapshot)?,
            &known,
        )
    }

    pub fn check_published_snapshot(&self, package: &[u8], witnesses: &[u8]) -> Result<()> {
        let mut known = CheckedPublication::read(witnesses, None)?;
        let package = AccountRootRecoveryPackage::decode_and_verify(package)?;
        known.root.verify_package(&package)?;
        known.package = Some(package);
        for earlier in &self.earlier {
            if known.revision >= earlier.revision {
                known.continues(earlier)?;
            } else {
                earlier.continues(&known)?;
            }
        }
        self.candidate.continues(&known)
    }

    pub fn unlock(self, passphrase: &[u8]) -> Result<VerifiedScopedRecovery> {
        ScopedRecoveryFiles::open(self.candidate, &self.stored, passphrase)
    }
}

pub struct VerifiedScopedRecovery {
    package: AccountRootRecoveryPackage,
    root_witness: AccountRootRecoveryWitness,
    metadata: ScopedRecoveryCompanion,
}

impl VerifiedScopedRecovery {
    pub fn account_id(&self) -> AccountId {
        self.package.account_id()
    }
    pub fn publication(&self) -> u64 {
        self.metadata.revision()
    }

    pub fn catalogue(&self) -> Option<&super::RecoveryCatalogue> {
        self.metadata.catalogue()
    }

    pub fn retained_metadata(&self) -> Option<&ScopedRecoveryCompanion> {
        self.metadata.catalogue().map(|_| &self.metadata)
    }
    pub fn signed_root_package(&self) -> Result<Vec<u8>> {
        Ok(self.package.encode()?)
    }
    pub fn devices(&self) -> impl ExactSizeIterator<Item = DeviceId> + '_ {
        self.package
            .device_list()
            .devices()
            .iter()
            .map(DeviceCertificate::device_id)
    }
    pub fn restore_root(
        &self,
        path: &Path,
        phrase: &AccountRecoveryPhrase,
    ) -> Result<AccountRootState> {
        let root = AccountRootState::recover(path, phrase, &self.package, &self.root_witness)?;
        self.fingerprint_summary(&root)?;
        Ok(root)
    }

    pub fn check_restored_root(&self, root: &AccountRootState) -> Result<()> {
        let (current, _) = root.export_recovery()?;
        continues_root(&current, &self.package)
    }

    pub fn fingerprint_summary(&self, root: &AccountRootState) -> Result<Vec<[u8; 32]>> {
        if root.account_id() != self.package.account_id() {
            return Err(ScopedRecoveryKitError::Invalid);
        }
        let mut fingerprints = Vec::new();
        for descriptor in self.metadata.descriptors() {
            let nonce = ScopedAuthorityNonce::from_protected_bytes(Zeroizing::new(
                descriptor.derivation_nonce,
            ))?;
            let fingerprint = root.scoped_authority_id(descriptor.scope, &nonce)?;
            if fingerprint.as_bytes() != &descriptor.authority {
                return Err(ScopedRecoveryKitError::Invalid);
            }
            fingerprints.push(descriptor.authority);
        }
        Ok(fingerprints)
    }

    pub fn verify_live(
        &self,
        root: &AccountRootState,
        current: &ScopedRecoveryCompanion,
    ) -> Result<()> {
        let (live_root, _) = root.export_recovery()?;
        if live_root != self.package || !self.metadata.same_exported_metadata(current) {
            return Err(ScopedRecoveryKitError::Invalid);
        }
        self.root_witness.verify_package(&live_root)?;
        self.fingerprint_summary(root)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RecoveryCardState, RecoveryCatalogue, RecoveryContact, RecoveryPairAddress, ScopedRecoveryDescriptor};
    use kilogram_identity::{
        DeviceEncryptionIdentity, DeviceIdentity, ScopedIdentityScope, ScopedPurpose,
    };

    #[test]
    fn recovery_catalogue_bundle_preserves_slots_and_checks_witnesses() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let (root, _) =
            AccountRootState::create_recoverable(directory.path().join("account-root"))?;
        let device = DeviceIdentity::generate()?;
        let encryption = DeviceEncryptionIdentity::generate()?;
        let certificate = root.issue_device_certificate(
            device.device_id(),
            encryption.public_key(),
            &DeviceCapability::MESSAGING,
        )?;
        root.publish_device_list(std::slice::from_ref(&certificate))?;
        let password = b"disposable catalogue test passphrase";
        let legacy = ScopedRecoveryFiles::capture(
            &root, &certificate, &ScopedRecoveryCompanion::new(1, Vec::new())?, password,
        )?;
        let state = [
            RecoveryCardState::Active,
            RecoveryCardState::Pending,
            RecoveryCardState::Blocked,
            RecoveryCardState::Removed,
        ];
        let catalogue = RecoveryCatalogue::new(
            state.into_iter().zip(0_u8..4).map(|(state, slot)| RecoveryContact {
                slot,
                label: format!("Тестовый контакт {}", slot + 1),
                state,
                legacy: Some(RecoveryPairAddress {
                    card: [slot + 1; 32],
                    wire: [[slot * 2 + 5; 32], [slot * 2 + 6; 32]],
                }),
                scoped: None,
                pending_scoped_card: None,
            }).collect(),
            Vec::new(),
        )?;
        let metadata = ScopedRecoveryCompanion::new(2, Vec::new())?.with_catalogue(catalogue.clone())?;
        let current = ScopedRecoveryFiles::capture(&root, &certificate, &metadata, password)?;
        let previous = KnownScopedRecovery {
            witnesses: &legacy.independent_witnesses,
            package: Some(&legacy.package),
        };
        let restored = ScopedRecoveryFiles::inspect(
            &current.package, &current.independent_witnesses, &[previous],
        )?.unlock(password)?;
        assert!(restored.catalogue() == Some(&catalogue));
        restored.verify_live(&root, &metadata)?;
        assert!(ScopedRecoveryFiles::verify(&legacy.package, &legacy.independent_witnesses, None, password)?
            .catalogue().is_none());
        assert!(ScopedRecoveryFiles::inspect(&current.package, &legacy.independent_witnesses, &[]).is_err());
        let mut wrong_version = current.package;
        wrong_version[..PACKAGE_MARKER.len()].copy_from_slice(PACKAGE_MARKER);
        assert!(ScopedRecoveryFiles::inspect(&wrong_version, &current.independent_witnesses, &[]).is_err());
        Ok(())
    }

    #[test]
    fn scoped_recovery_signed_witness_and_recovered_root_preserve_exact_fingerprint()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let (root, phrase) =
            AccountRootState::create_recoverable(directory.path().join("account-root"))?;
        let device = DeviceIdentity::generate()?;
        let encryption = DeviceEncryptionIdentity::generate()?;
        let certificate = root.issue_device_certificate(
            device.device_id(),
            encryption.public_key(),
            &DeviceCapability::MESSAGING,
        )?;
        root.publish_device_list(std::slice::from_ref(&certificate))?;
        let scope = ScopedIdentityScope {
            purpose: ScopedPurpose::Direct,
            id: [4; 32],
            incarnation: [5; 32],
        };
        let nonce = ScopedAuthorityNonce::generate()?;
        let fingerprint = *root.scoped_authority_id(scope, &nonce)?.as_bytes();
        let metadata = |revision| {
            ScopedRecoveryCompanion::new(
                revision,
                vec![ScopedRecoveryDescriptor {
                    scope,
                    authority: fingerprint,
                    device_revision: 1,
                    inactive: false,
                    derivation_nonce: *nonce.protected_bytes(),
                    peers: Vec::new(),
                    wire: Some([[6; 32], [7; 32]]),
                    transition: None,
                }],
            )
        };
        let passphrase = b"disposable scoped recovery passphrase";
        let initial = ScopedRecoveryFiles::capture(&root, &certificate, &metadata(1)?, passphrase)?;
        let current = ScopedRecoveryFiles::capture(&root, &certificate, &metadata(2)?, passphrase)?;
        assert!(
            ScopedRecoveryFiles::verify(
                &initial.package,
                &initial.independent_witnesses,
                Some(&current.independent_witnesses),
                passphrase
            )
            .is_err()
        );
        assert!(
            ScopedRecoveryFiles::verify(
                &current.package,
                &initial.independent_witnesses,
                None,
                passphrase
            )
            .is_err()
        );
        assert!(ScopedRecoveryFiles::verify(&current.package, &[], None, passphrase).is_err());
        assert!(
            ScopedRecoveryFiles::verify(
                &current.package,
                &current.independent_witnesses,
                None,
                b"other disposable password"
            )
            .is_err()
        );
        let verified = ScopedRecoveryFiles::verify(
            &current.package,
            &current.independent_witnesses,
            None,
            passphrase,
        )?;
        verified.verify_live(&root, &metadata(2)?)?;
        assert!(verified.verify_live(&root, &metadata(3)?).is_err());
        let restored = AccountRootState::recover(
            directory.path().join("restored-root-only"),
            &phrase,
            &verified.package,
            &verified.root_witness,
        )?;
        assert_eq!(verified.fingerprint_summary(&restored)?, vec![fingerprint]);
        root.revoke_device(device.device_id())?;
        assert!(
            ScopedRecoveryFiles::capture(&root, &certificate, &metadata(2)?, passphrase).is_err()
        );
        Ok(())
    }
}
