//! A sealed companion and its independently kept witnesses. Verification
//! yields metadata for comparison. Granting a signer is a separate Owner act.
use super::{MAX_RECOVERY_PACKAGE_BYTES, ScopedRecoveryCompanion, StateError};
use kilogram_identity::{
    AccountRootRecoveryPackage, AccountRootRecoveryWitness, AccountRootState, DeviceCapability,
    DeviceCertificate, IdentityError, ScopedAuthorityNonce, ScopedRecoveryWitness,
    verify_device_authorization_with_snapshot,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const PACKAGE_MARKER: &[u8] = b"KILOGRAM-SCOPE-BUNDLE1\0";
const WITNESS_MARKER: &[u8] = b"KILOGRAM-SCOPE-WITNESSES1\0";
pub const SCOPED_BUNDLE_CAP: usize = 2 * MAX_RECOVERY_PACKAGE_BYTES;

#[derive(thiserror::Error, Debug)]
pub enum ScopedRecoveryKitError {
    #[error("Scoped recovery kit is invalid or does not match the retained checkpoint")]
    Invalid,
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

fn encode(marker: &[u8], data: &impl Serialize) -> Result<Vec<u8>> {
    let payload = postcard::to_allocvec(data)?;
    if marker.len() + payload.len() > SCOPED_BUNDLE_CAP {
        return Err(ScopedRecoveryKitError::Invalid);
    }
    Ok([marker, payload.as_slice()].concat())
}

fn decode<T: for<'a> Deserialize<'a> + Serialize>(marker: &[u8], raw: &[u8]) -> Result<T> {
    if raw.len() > SCOPED_BUNDLE_CAP { return Err(ScopedRecoveryKitError::Invalid); }
    let payload = raw.strip_prefix(marker).ok_or(ScopedRecoveryKitError::Invalid)?;
    let record = postcard::from_bytes(payload)?;
    if postcard::to_allocvec(&record)? != payload { return Err(ScopedRecoveryKitError::Invalid); }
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
            root.account_id(), authorized, &root.authority_snapshot()?, &DeviceCapability::MESSAGING,
        )?;
        let (package, root_witness) = root.export_recovery()?;
        let protected = metadata.seal(package.package_id()?, passphrase)?;
        let revision = metadata.revision();
        let scoped = root.witness_scoped_recovery(&package, revision, *blake3::hash(&protected).as_bytes())?;
        let verified_revision = scoped.verify_bundle(&package, &root_witness, &protected, None)?;
        if revision != verified_revision { return Err(ScopedRecoveryKitError::Invalid); }
        verify_device_authorization_with_snapshot(
            root.account_id(), authorized, &root.authority_snapshot()?, &DeviceCapability::MESSAGING,
        )?;
        Ok(Self {
            package: encode(PACKAGE_MARKER, &ProtectedPackage { root: package.encode()?, companion: protected })?,
            independent_witnesses: encode(WITNESS_MARKER, &Witnesses { root: root_witness.encode()?, scoped: scoped.encode()? })?,
            revision,
        })
    }

    pub fn verify(
        raw: &[u8], proof: &[u8], known: Option<&[u8]>, passphrase: &[u8],
    ) -> Result<VerifiedScopedRecovery> {
        let stored: ProtectedPackage = decode(PACKAGE_MARKER, raw)?;
        let proof: Witnesses = decode(WITNESS_MARKER, proof)?;
        let known: Option<Witnesses> = known.map(|raw| decode(WITNESS_MARKER, raw)).transpose()?;
        let known_scoped = known.as_ref().map(|value| ScopedRecoveryWitness::decode(&value.scoped)).transpose()?;
        let package = AccountRootRecoveryPackage::decode_and_verify(&stored.root)?;
        let root_witness = AccountRootRecoveryWitness::decode_and_verify(&proof.root)?;
        let witness = ScopedRecoveryWitness::decode(&proof.scoped)?;
        let revision = witness.verify_bundle(&package, &root_witness, &stored.companion, known_scoped.as_ref())?;
        let metadata = ScopedRecoveryCompanion::open(&stored.companion, package.package_id()?, revision, passphrase)?;
        Ok(VerifiedScopedRecovery { package, root_witness, metadata })
    }
}

pub struct VerifiedScopedRecovery {
    package: AccountRootRecoveryPackage,
    root_witness: AccountRootRecoveryWitness,
    metadata: ScopedRecoveryCompanion,
}

impl VerifiedScopedRecovery {
    pub fn fingerprint_summary(&self, root: &AccountRootState) -> Result<Vec<[u8; 32]>> {
        if root.account_id() != self.package.account_id() { return Err(ScopedRecoveryKitError::Invalid); }
        let mut fingerprints = Vec::new();
        for descriptor in self.metadata.descriptors() {
            let nonce = ScopedAuthorityNonce::from_protected_bytes(Zeroizing::new(descriptor.derivation_nonce))?;
            let fingerprint = root.scoped_authority_id(descriptor.scope, &nonce)?;
            if fingerprint.as_bytes() != &descriptor.authority { return Err(ScopedRecoveryKitError::Invalid); }
            fingerprints.push(descriptor.authority);
        }
        Ok(fingerprints)
    }

    pub fn verify_live(&self, root: &AccountRootState, current: &ScopedRecoveryCompanion) -> Result<()> {
        let (live_root, _) = root.export_recovery()?;
        if live_root != self.package || current != &self.metadata { return Err(ScopedRecoveryKitError::Invalid); }
        self.root_witness.verify_package(&live_root)?;
        self.fingerprint_summary(root)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ScopedRecoveryDescriptor;
    use kilogram_identity::{DeviceEncryptionIdentity, DeviceIdentity, ScopedIdentityScope, ScopedPurpose};

    #[test]
    fn scoped_recovery_signed_witness_and_recovered_root_preserve_exact_fingerprint() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let (root, phrase) = AccountRootState::create_recoverable(directory.path().join("account-root"))?;
        let device = DeviceIdentity::generate()?;
        let encryption = DeviceEncryptionIdentity::generate()?;
        let certificate = root.issue_device_certificate(device.device_id(), encryption.public_key(), &DeviceCapability::MESSAGING)?;
        root.publish_device_list(std::slice::from_ref(&certificate))?;
        let scope = ScopedIdentityScope { purpose: ScopedPurpose::Direct, id: [4; 32], incarnation: [5; 32] };
        let nonce = ScopedAuthorityNonce::generate()?;
        let fingerprint = *root.scoped_authority_id(scope, &nonce)?.as_bytes();
        let metadata = |revision| ScopedRecoveryCompanion::new(revision, vec![ScopedRecoveryDescriptor {
            scope, authority: fingerprint, device_revision: 1, inactive: false,
            derivation_nonce: *nonce.protected_bytes(), peers: Vec::new(),
            wire: Some([[6; 32], [7; 32]]), transition: None,
        }]);
        let passphrase = b"disposable scoped recovery passphrase";
        let initial = ScopedRecoveryFiles::capture(&root, &certificate, &metadata(1)?, passphrase)?;
        let current = ScopedRecoveryFiles::capture(&root, &certificate, &metadata(2)?, passphrase)?;
        assert!(ScopedRecoveryFiles::verify(&initial.package, &initial.independent_witnesses, Some(&current.independent_witnesses), passphrase).is_err());
        assert!(ScopedRecoveryFiles::verify(&current.package, &initial.independent_witnesses, None, passphrase).is_err());
        assert!(ScopedRecoveryFiles::verify(&current.package, &[], None, passphrase).is_err());
        assert!(ScopedRecoveryFiles::verify(&current.package, &current.independent_witnesses, None, b"other disposable password").is_err());
        let verified = ScopedRecoveryFiles::verify(&current.package, &current.independent_witnesses, None, passphrase)?;
        verified.verify_live(&root, &metadata(2)?)?;
        assert!(verified.verify_live(&root, &metadata(3)?).is_err());
        let restored = AccountRootState::recover(directory.path().join("restored-root-only"), &phrase,
            &verified.package, &verified.root_witness)?;
        assert_eq!(verified.fingerprint_summary(&restored)?, vec![fingerprint]);
        root.revoke_device(device.device_id())?;
        assert!(ScopedRecoveryFiles::capture(&root, &certificate, &metadata(2)?, passphrase).is_err());
        Ok(())
    }
}
