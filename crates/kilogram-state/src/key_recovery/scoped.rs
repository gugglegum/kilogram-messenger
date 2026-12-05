use super::{
    MAX_RECOVERY_PACKAGE_BYTES, RECOVERY_NONCE_BYTES, RECOVERY_SALT_BYTES, RecoveryEnvelope,
    RecoveryHeader, StateError, decrypt_payload, encrypt_payload, production_header,
    validate_passphrase,
};
use kilogram_protocol::ordered_dialog_v2::{ScopedIdentityScope, ScopedPurpose};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const MAGIC: &[u8; 16] = b"KILOGRAM-SCOPE01";
const AAD_DOMAIN: &[u8] = b"kilogram:scoped-recovery-companion/v1\0";
const MAX_PLAINTEXT_BYTES: usize = 48 * 1024;
const MAX_DESCRIPTORS: usize = 8;
const MAX_PEERS: usize = 4;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedRecoveryPeerPin {
    pub scope: ScopedIdentityScope,
    pub authority: [u8; 32],
    pub revision: u64,
    pub digest: [u8; 32],
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedRecoveryTransition {
    pub legacy_wire: [[u8; 32]; 2],
    pub intent: [u8; 32],
}

#[derive(Eq, PartialEq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct ScopedRecoveryDescriptor {
    #[zeroize(skip)]
    pub scope: ScopedIdentityScope,
    #[zeroize(skip)]
    pub authority: [u8; 32],
    #[zeroize(skip)]
    pub device_revision: u64,
    #[zeroize(skip)]
    pub inactive: bool,
    pub derivation_nonce: [u8; 32],
    #[zeroize(skip)]
    pub peers: Vec<ScopedRecoveryPeerPin>,
    #[zeroize(skip)]
    pub wire: Option<[[u8; 32]; 2]>,
    #[zeroize(skip)]
    pub transition: Option<ScopedRecoveryTransition>,
}

/// Metadata only. This type has no device keys, history, ratchet state,
/// delivery debt, or author counters and cannot reopen a lane.
#[derive(Eq, PartialEq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct ScopedRecoveryCompanion {
    #[zeroize(skip)]
    version: u8,
    #[zeroize(skip)]
    revision: u64,
    descriptors: Vec<ScopedRecoveryDescriptor>,
}

impl ScopedRecoveryCompanion {
    pub fn new(
        revision: u64,
        descriptors: Vec<ScopedRecoveryDescriptor>,
    ) -> Result<Self, StateError> {
        let value = Self {
            version: 1,
            revision,
            descriptors,
        };
        value.validate()?;
        Ok(value)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn with_publication_revision(mut self, revision: u64) -> Result<Self, StateError> {
        self.revision = revision;
        self.validate()?;
        Ok(self)
    }

    /// Local comparison of the exported identity descriptors independent of
    /// envelope/publication numbering. Keep this digest inside the Owner.
    pub fn metadata_digest(&self) -> Result<[u8; 32], StateError> {
        let raw = Zeroizing::new(postcard::to_allocvec(&self.descriptors)?);
        Ok(*blake3::hash(&raw).as_bytes())
    }

    pub fn descriptors(&self) -> &[ScopedRecoveryDescriptor] {
        &self.descriptors
    }

    pub fn with_room_descriptors(mut self, descriptors: Vec<ScopedRecoveryDescriptor>) -> Result<Self, StateError> {
        if descriptors.iter().any(|entry| entry.scope.purpose == ScopedPurpose::Direct) {
            return Err(StateError::VaultRecoveryAuthenticationFailed);
        }
        self.descriptors.extend(descriptors);
        self.validate()?;
        Ok(self)
    }

    pub fn seal(&self, root_package: [u8; 32], passphrase: &[u8]) -> Result<Vec<u8>, StateError> {
        self.validate()?;
        validate_passphrase(passphrase)?;
        let plaintext = Zeroizing::new(postcard::to_allocvec(self)?);
        if plaintext.len() > MAX_PLAINTEXT_BYTES {
            return Err(StateError::VaultRecoveryPackageTooLarge(plaintext.len()));
        }
        let mut salt = [0; RECOVERY_SALT_BYTES];
        let mut nonce = [0; RECOVERY_NONCE_BYTES];
        getrandom::fill(&mut salt).map_err(StateError::VaultSecureRandom)?;
        getrandom::fill(&mut nonce).map_err(StateError::VaultSecureRandom)?;
        let header = production_header(salt, nonce);
        let aad = companion_aad(&header, root_package)?;
        let ciphertext = encrypt_payload(passphrase, &header, &aad, &plaintext)?;
        let envelope = postcard::to_allocvec(&RecoveryEnvelope { header, ciphertext })?;
        let encoded = [MAGIC.as_slice(), envelope.as_slice()].concat();
        if encoded.len() > MAX_RECOVERY_PACKAGE_BYTES {
            return Err(StateError::VaultRecoveryPackageTooLarge(encoded.len()));
        }
        Ok(encoded)
    }

    /// Call after verifying both independent witnesses. Binding the package ID
    /// into AAD and the revision into the plaintext makes interchanging the
    /// components fail even when the passphrases are the same.
    pub fn open(
        encoded: &[u8],
        root_package: [u8; 32],
        expected_revision: u64,
        passphrase: &[u8],
    ) -> Result<Self, StateError> {
        validate_passphrase(passphrase)?;
        if encoded.len() > MAX_RECOVERY_PACKAGE_BYTES {
            return Err(StateError::VaultRecoveryPackageTooLarge(encoded.len()));
        }
        let payload = encoded
            .strip_prefix(MAGIC)
            .ok_or(StateError::VaultRecoveryAuthenticationFailed)?;
        let envelope: RecoveryEnvelope = postcard::from_bytes(payload)?;
        let aad = companion_aad(&envelope.header, root_package)?;
        let plain = decrypt_payload(passphrase, &envelope, &aad)?;
        if plain.len() > MAX_PLAINTEXT_BYTES {
            return Err(StateError::VaultRecoveryPackageTooLarge(plain.len()));
        }
        let value: Self = postcard::from_bytes(&plain)?;
        value.validate()?;
        if value.revision != expected_revision
            || *Zeroizing::new(postcard::to_allocvec(&value)?) != *plain
        {
            return Err(StateError::VaultRecoveryAuthenticationFailed);
        }
        Ok(value)
    }

    fn validate(&self) -> Result<(), StateError> {
        let mut scopes = std::collections::BTreeSet::new();
        if self.version != 1 || self.revision == 0 || self.descriptors.len() > MAX_DESCRIPTORS {
            return Err(StateError::VaultRecoveryAuthenticationFailed);
        }
        for descriptor in &self.descriptors {
            let scope = descriptor.scope;
            if [
                scope.id,
                scope.incarnation,
                descriptor.authority,
                descriptor.derivation_nonce,
            ]
            .contains(&[0; 32])
                || !scopes.insert(scope.id)
                || descriptor.device_revision == 0
                || descriptor.peers.len() > MAX_PEERS
                || (scope.purpose == ScopedPurpose::Direct) != descriptor.wire.is_some()
                || descriptor
                    .wire
                    .is_some_and(|wire| wire.contains(&[0; 32]) || wire[0] == wire[1])
                || descriptor.transition.is_some_and(|transition| {
                    descriptor.wire.is_none_or(|wire| {
                        transition.intent == [0; 32]
                            || transition.legacy_wire.contains(&[0; 32])
                            || transition.legacy_wire[0] == transition.legacy_wire[1]
                            || transition.legacy_wire.iter().any(|id| wire.contains(id))
                    })
                })
            {
                return Err(StateError::VaultRecoveryAuthenticationFailed);
            }
            let mut authorities = std::collections::BTreeSet::new();
            for pin in &descriptor.peers {
                if pin.scope.purpose != scope.purpose
                    || pin.scope.id != scope.id
                    || pin.scope.incarnation == [0; 32]
                    || (scope.purpose == ScopedPurpose::Direct
                        && pin.scope.incarnation != scope.incarnation)
                    || !authorities.insert(pin.authority)
                    || [pin.authority, pin.digest].contains(&[0; 32])
                    || pin.authority == descriptor.authority
                    || pin.revision == 0
                {
                    return Err(StateError::VaultRecoveryAuthenticationFailed);
                }
            }
        }
        Ok(())
    }
}

fn companion_aad(header: &RecoveryHeader, root_package: [u8; 32]) -> Result<Vec<u8>, StateError> {
    if root_package == [0; 32] {
        return Err(StateError::VaultRecoveryAuthenticationFailed);
    }
    let encoded = postcard::to_allocvec(header)?;
    Ok([
        AAD_DOMAIN,
        MAGIC.as_slice(),
        &root_package,
        encoded.as_slice(),
    ]
    .concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_recovery_companion_requires_exact_package_and_revision() -> Result<(), StateError> {
        let scope = ScopedIdentityScope {
            purpose: ScopedPurpose::Direct,
            id: [1; 32],
            incarnation: [2; 32],
        };
        let companion = ScopedRecoveryCompanion::new(
            7,
            vec![ScopedRecoveryDescriptor {
                scope,
                authority: [3; 32],
                device_revision: 4,
                inactive: false,
                derivation_nonce: [5; 32],
                peers: vec![ScopedRecoveryPeerPin {
                    scope,
                    authority: [6; 32],
                    revision: 1,
                    digest: [7; 32],
                }],
                wire: Some([[8; 32], [9; 32]]),
                transition: None,
            }],
        )?;
        let phrase = b"disposable test phrase for scoped backup";
        let package = [10; 32];
        let sealed = companion.seal(package, phrase)?;
        assert!(ScopedRecoveryCompanion::open(&sealed, package, 7, phrase)? == companion);
        assert!(matches!(
            ScopedRecoveryCompanion::open(&sealed, [11; 32], 7, phrase),
            Err(StateError::VaultRecoveryAuthenticationFailed)
        ));
        assert!(matches!(
            ScopedRecoveryCompanion::open(&sealed, package, 6, phrase),
            Err(StateError::VaultRecoveryAuthenticationFailed)
        ));
        assert!(matches!(
            ScopedRecoveryCompanion::open(
                &sealed,
                package,
                7,
                b"a different disposable passphrase"
            ),
            Err(StateError::VaultRecoveryAuthenticationFailed)
        ));
        Ok(())
    }
}
