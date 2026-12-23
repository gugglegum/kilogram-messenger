use super::{
    AccountAuthoritySnapshot, AccountId, AccountRootIdentity, AccountRootRecoveryPackage,
    AccountRootRecoveryWitness, AccountRootState, ConversationMembershipSnapshot,
    ConversationScopeId, Deserialize, DeviceCapability, DeviceCertificate, DeviceId,
    EncryptionPublicKey, IdentityError, Serialize, Zeroizing, authority_signing_bytes,
    verify_device_authorization_with_snapshot,
};

const DERIVATION_DOMAIN: &str = "Kilogram application scoped authority signing key v1";
const GRANT_DOMAIN: &[u8] = b"kilogram:scoped-authority-grant-signature:v1\0";
const WITNESS_DOMAIN: &[u8] = b"kilogram:scoped-recovery-companion-witness:v1\0";
pub const MAX_SCOPED_GRANT_BYTES: usize = 1024;
const MESSAGING: &[DeviceCapability] = &DeviceCapability::MESSAGING;

mod advance;
mod catalogue_witness;
pub use catalogue_witness::ScopedCatalogueWitness;
pub use advance::{ScopedAdvanceClaim, ScopedAdvanceFrontier, ScopedAuthorityAdvance};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ScopedPurpose {
    Direct,
    Group,
    Channel,
}

/// A public domain label. It conveys no authority by itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedIdentityScope {
    pub purpose: ScopedPurpose,
    pub id: [u8; 32],
    pub incarnation: [u8; 32],
}

impl ScopedIdentityScope {
    fn validate(self) -> Result<(), IdentityError> {
        if self.id == [0; 32] || self.incarnation == [0; 32] {
            return Err(IdentityError::InvalidScopedGrant);
        }
        Ok(())
    }
}

/// Local derivation metadata. This cannot be serialized into a public grant.
pub struct ScopedAuthorityNonce(Zeroizing<[u8; 32]>);

impl ScopedAuthorityNonce {
    pub fn generate() -> Result<Self, IdentityError> {
        let mut bytes = Zeroizing::new([0; 32]);
        getrandom::fill(&mut bytes[..]).map_err(IdentityError::SecureRandom)?;
        Ok(Self(bytes))
    }

    pub fn from_protected_bytes(bytes: Zeroizing<[u8; 32]>) -> Result<Self, IdentityError> {
        if *bytes == [0; 32] {
            return Err(IdentityError::InvalidScopedGrant);
        }
        Ok(Self(bytes))
    }

    pub fn protected_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct ActiveDevice {
    certificate: DeviceCertificate,
    snapshot: AccountAuthoritySnapshot,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct GrantContent {
    version: u8,
    scope: ScopedIdentityScope,
    authority: AccountId,
    revision: u64,
    active: Option<ActiveDevice>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedGrant {
    content: GrantContent,
    signature: Vec<u8>,
}

/// A pin is created only after the application has confirmed the authority for
/// this scope. The digest distinguishes two decisions at the same revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedAuthorityFloor {
    pub scope: ScopedIdentityScope,
    pub authority: AccountId,
    pub revision: u64,
    pub digest: [u8; 32],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedScopedGrant {
    grant: ScopedGrant,
    floor: ScopedAuthorityFloor,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct RecoveryBinding {
    version: u8,
    root: AccountId,
    package: [u8; 32],
    authority_revision: u64,
    scoped_revision: u64,
    companion: [u8; 32],
}

/// Kept independently of the companion. This proof is never part of a peer
/// credential and conveys no authority to open an old C.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedRecoveryWitness {
    binding: RecoveryBinding,
    signature: Vec<u8>,
}

impl ScopedRecoveryWitness {
    /// Return the publication pin only when both signed witnesses identify
    /// the same Root checkpoint.
    pub fn publication(
        &self,
        root: &AccountRootRecoveryWitness,
    ) -> Result<(u64, [u8; 32]), IdentityError> {
        self.verify()?;
        root.verify()?;
        if self.binding.root != root.account_id()
            || &self.binding.package != root.package_id()
            || self.binding.authority_revision != root.authority_revision()
        {
            return Err(IdentityError::ScopedRecoveryMismatch);
        }
        Ok((self.binding.scoped_revision, self.binding.companion))
    }

    pub fn encode(&self) -> Result<Vec<u8>, IdentityError> {
        self.verify()?;
        Ok(postcard::to_allocvec(self)?)
    }

    pub fn decode(raw: &[u8]) -> Result<Self, IdentityError> {
        if raw.len() > 512 {
            return Err(IdentityError::ScopedRecoveryMismatch);
        }
        let witness: Self = postcard::from_bytes(raw)?;
        if witness.encode()? != raw {
            return Err(IdentityError::ScopedRecoveryMismatch);
        }
        Ok(witness)
    }

    fn verify(&self) -> Result<(), IdentityError> {
        let binding = &self.binding;
        if binding.version != 1
            || binding.scoped_revision == 0
            || binding.package == [0; 32]
            || binding.companion == [0; 32]
        {
            return Err(IdentityError::ScopedRecoveryMismatch);
        }
        binding.root.verify(
            &authority_signing_bytes(WITNESS_DOMAIN, binding)?,
            &self.signature,
        )
    }

    /// Validate against the independently retained Root recovery witness and
    /// the companion bytes. Local knowledge may additionally pin a newer
    /// scoped checkpoint.
    pub fn verify_bundle(
        &self,
        package: &AccountRootRecoveryPackage,
        root_witness: &AccountRootRecoveryWitness,
        companion_raw: &[u8],
        local_floor: Option<&Self>,
    ) -> Result<u64, IdentityError> {
        let (revision, companion) = self.publication(root_witness)?;
        root_witness.verify_package(package)?;
        let binding = &self.binding;
        if companion != *blake3::hash(companion_raw).as_bytes() {
            return Err(IdentityError::ScopedRecoveryMismatch);
        }
        if let Some(known) = local_floor {
            known.verify()?;
            if known.binding.root != binding.root
                || known.binding.authority_revision > binding.authority_revision
                || known.binding.scoped_revision > binding.scoped_revision
                || (known.binding.scoped_revision == binding.scoped_revision
                    && known.binding.authority_revision == binding.authority_revision
                    && known != self)
            {
                return Err(IdentityError::ScopedRecoveryMismatch);
            }
        }
        Ok(revision)
    }
}

impl AccountRootState {
    /// Offline permission signer. A scoped signing key never leaves this
    /// operation. The caller constructs and validates the canonical OD2
    /// consent body and applies its own captured UI/Owner generation fence.
    pub fn sign_scoped_context_consent(
        &self,
        local_device: &DeviceCertificate,
        grant: &VerifiedScopedGrant,
        nonce: &ScopedAuthorityNonce,
        canonical_consent: &[u8],
    ) -> Result<[u8; 64], IdentityError> {
        if grant.floor().scope.purpose != ScopedPurpose::Direct || canonical_consent.len() > 4096 {
            return Err(IdentityError::ScopedGrantBinding);
        }
        let _lock = self.acquire_authority_write_lock()?;
        self.verify_scoped_local_device(local_device)?;
        let authority = self.derive_scoped_authority(grant.floor().scope, nonce)?;
        grant.check_pin(grant.floor().scope, authority.account_id())?;
        grant.active_credential()?;
        let message = [b"kg:od2:consent\0".as_slice(), canonical_consent].concat();
        Ok(authority.sign(&message))
    }

    pub fn sign_scoped_context_membership(
        &self,
        local_device: &DeviceCertificate,
        grants: [&VerifiedScopedGrant; 2],
        nonce: &ScopedAuthorityNonce,
        context: [u8; 32],
    ) -> Result<ConversationMembershipSnapshot, IdentityError> {
        let first = grants[0].floor();
        let second = grants[1].floor();
        if first.scope.purpose != ScopedPurpose::Direct
            || first.scope != second.scope
            || first.authority.as_bytes() >= second.authority.as_bytes()
            || context == [0; 32]
        {
            return Err(IdentityError::ScopedGrantBinding);
        }
        grants[0].active_credential()?;
        grants[1].active_credential()?;
        let _lock = self.acquire_authority_write_lock()?;
        self.verify_scoped_local_device(local_device)?;
        let authority = self.derive_scoped_authority(first.scope, nonce)?;
        grants[0].check_pin(first.scope, authority.account_id())?;
        ConversationMembershipSnapshot::issue(
            &authority,
            ConversationScopeId::from_bytes(context),
            first.revision,
            vec![first.authority, second.authority],
        )
    }

    fn verify_scoped_local_device(
        &self,
        local_device: &DeviceCertificate,
    ) -> Result<(), IdentityError> {
        verify_device_authorization_with_snapshot(
            self.identity.account_id(),
            local_device,
            &self.authority_snapshot()?,
            MESSAGING,
        )?;
        Ok(())
    }

    pub fn witness_scoped_recovery(
        &self,
        package: &AccountRootRecoveryPackage,
        scoped_revision: u64,
        companion_digest: [u8; 32],
    ) -> Result<ScopedRecoveryWitness, IdentityError> {
        let _lock = self.acquire_authority_write_lock()?;
        let (current, _) = self.capture_recovery_unlocked()?;
        if &current != package || scoped_revision == 0 || companion_digest == [0; 32] {
            return Err(IdentityError::ScopedRecoveryMismatch);
        }
        let binding = RecoveryBinding {
            version: 1,
            root: current.account_id(),
            package: current.package_id()?,
            authority_revision: current.authority_revision(),
            scoped_revision,
            companion: companion_digest,
        };
        let signature = self
            .identity
            .sign(&authority_signing_bytes(WITNESS_DOMAIN, &binding)?);
        Ok(ScopedRecoveryWitness {
            binding,
            signature: signature.to_vec(),
        })
    }

    fn derive_scoped_authority(
        &self,
        scope: ScopedIdentityScope,
        nonce: &ScopedAuthorityNonce,
    ) -> Result<AccountRootIdentity, IdentityError> {
        scope.validate()?;
        let root_secret = Zeroizing::new(self.identity.secret_bytes());
        let mut material = Zeroizing::new([0; 129]);
        material[..32].copy_from_slice(&root_secret[..]);
        material[32..64].copy_from_slice(nonce.protected_bytes());
        material[64] = match scope.purpose {
            ScopedPurpose::Direct => 1,
            ScopedPurpose::Group => 2,
            ScopedPurpose::Channel => 3,
        };
        material[65..97].copy_from_slice(&scope.id);
        material[97..].copy_from_slice(&scope.incarnation);
        Ok(AccountRootIdentity::from_secret_bytes(blake3::derive_key(
            DERIVATION_DOMAIN,
            &material[..],
        )))
    }

    pub fn scoped_authority_id(
        &self,
        scope: ScopedIdentityScope,
        nonce: &ScopedAuthorityNonce,
    ) -> Result<AccountId, IdentityError> {
        Ok(self.derive_scoped_authority(scope, nonce)?.account_id())
    }

    /// Prepare a grant signed by the contextual authority, with a single
    /// active credential or a complete inactive state. The Owner assigns the
    /// monotone revision, fences current policy, persists, and then dispatches.
    pub fn prepare_scoped_grant(
        &self,
        local_device: &DeviceCertificate,
        scope: ScopedIdentityScope,
        nonce: &ScopedAuthorityNonce,
        revision: u64,
        device: Option<(DeviceId, EncryptionPublicKey)>,
    ) -> Result<VerifiedScopedGrant, IdentityError> {
        let certificate_sequence = revision
            .checked_sub(1)
            .ok_or(IdentityError::InvalidScopedGrant)?;
        let _lock = self.acquire_authority_write_lock()?;
        self.verify_scoped_local_device(local_device)?;
        let authority = self.derive_scoped_authority(scope, nonce)?;
        let active = match device {
            Some((signing, encryption)) => {
                if signing == local_device.device_id()
                    || encryption == local_device.encryption_public_key()
                {
                    return Err(IdentityError::ScopedGrantBinding);
                }
                Some(ActiveDevice {
                    certificate: DeviceCertificate::issue(
                        &authority,
                        signing,
                        encryption,
                        certificate_sequence,
                        MESSAGING,
                    )?,
                    snapshot: AccountAuthoritySnapshot::issue(&authority, revision, Vec::new())?,
                })
            }
            None => None,
        };
        let content = GrantContent {
            version: 1,
            scope,
            authority: authority.account_id(),
            revision,
            active,
        };
        let signature = authority.sign(&authority_signing_bytes(GRANT_DOMAIN, &content)?);
        ScopedGrant {
            content,
            signature: signature.to_vec(),
        }
        .verify()
    }
}

impl ScopedGrant {
    pub fn decode(raw: &[u8]) -> Result<VerifiedScopedGrant, IdentityError> {
        if raw.len() > MAX_SCOPED_GRANT_BYTES {
            return Err(IdentityError::InvalidScopedGrant);
        }
        let grant: Self = postcard::from_bytes(raw)?;
        let verified = grant.verify()?;
        if verified.encode()? != raw {
            return Err(IdentityError::InvalidScopedGrant);
        }
        Ok(verified)
    }

    fn verify(self) -> Result<VerifiedScopedGrant, IdentityError> {
        let content = &self.content;
        if content.version != 1 || content.revision == 0 {
            return Err(IdentityError::InvalidScopedGrant);
        }
        content.scope.validate()?;
        content.authority.verify(
            &authority_signing_bytes(GRANT_DOMAIN, content)?,
            &self.signature,
        )?;
        if let Some(active) = &content.active {
            if active.snapshot.revision() != content.revision
                || !active.snapshot.revocations().is_empty()
                || active.certificate.authority_sequence() != content.revision - 1
                || active.certificate.capabilities() != MESSAGING
            {
                return Err(IdentityError::InvalidScopedGrant);
            }
            verify_device_authorization_with_snapshot(
                content.authority,
                &active.certificate,
                &active.snapshot,
                MESSAGING,
            )?;
        }
        let encoded = postcard::to_allocvec(&self)?;
        if encoded.len() > MAX_SCOPED_GRANT_BYTES {
            return Err(IdentityError::InvalidScopedGrant);
        }
        Ok(VerifiedScopedGrant {
            floor: ScopedAuthorityFloor {
                scope: content.scope,
                authority: content.authority,
                revision: content.revision,
                digest: *blake3::hash(&encoded).as_bytes(),
            },
            grant: self,
        })
    }
}

impl VerifiedScopedGrant {
    pub fn encode(&self) -> Result<Vec<u8>, IdentityError> {
        Ok(postcard::to_allocvec(&self.grant)?)
    }

    pub fn floor(&self) -> ScopedAuthorityFloor {
        self.floor
    }

    pub fn check_pin(
        &self,
        scope: ScopedIdentityScope,
        authority: AccountId,
    ) -> Result<(), IdentityError> {
        if self.floor.scope != scope || self.floor.authority != authority {
            return Err(IdentityError::ScopedGrantBinding);
        }
        Ok(())
    }

    pub fn check_floor(&self, known: ScopedAuthorityFloor) -> Result<(), IdentityError> {
        self.check_pin(known.scope, known.authority)?;
        if self.floor.revision < known.revision
            || (self.floor.revision == known.revision && self.floor.digest != known.digest)
        {
            return Err(IdentityError::ScopedGrantRollback);
        }
        Ok(())
    }

    pub fn active_credential(
        &self,
    ) -> Result<(&DeviceCertificate, &AccountAuthoritySnapshot), IdentityError> {
        let active = self
            .grant
            .content
            .active
            .as_ref()
            .ok_or(IdentityError::ScopedDeviceInactive)?;
        Ok((&active.certificate, &active.snapshot))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeviceEncryptionIdentity, DeviceIdentity};

    #[test]
    fn scoped_grant_pins_application_authority_and_revocation_independently()
    -> Result<(), IdentityError> {
        let directory = tempfile::tempdir()?;
        let root = AccountRootState::create(directory.path())?;
        let profile_device = DeviceIdentity::generate()?;
        let profile_encryption = DeviceEncryptionIdentity::generate()?;
        let local = root.issue_device_certificate(
            profile_device.device_id(),
            profile_encryption.public_key(),
            MESSAGING,
        )?;
        let nonce = ScopedAuthorityNonce::generate()?;
        let scope = ScopedIdentityScope {
            purpose: ScopedPurpose::Direct,
            id: [1; 32],
            incarnation: [2; 32],
        };
        let other_scope = ScopedIdentityScope {
            purpose: ScopedPurpose::Channel,
            ..scope
        };
        let device = DeviceIdentity::generate()?;
        let encryption = DeviceEncryptionIdentity::generate()?;
        let active = root.prepare_scoped_grant(
            &local,
            scope,
            &nonce,
            1,
            Some((device.device_id(), encryption.public_key())),
        )?;
        let encoded = active.encode()?;
        let decoded = ScopedGrant::decode(&encoded)?;
        assert_eq!(decoded, active);
        assert_ne!(active.floor().authority, local.account_id());
        assert_ne!(
            active.floor().authority,
            root.scoped_authority_id(other_scope, &nonce)?
        );
        assert!(matches!(
            decoded.check_pin(other_scope, active.floor().authority),
            Err(IdentityError::ScopedGrantBinding)
        ));
        let inactive = root.prepare_scoped_grant(&local, scope, &nonce, 2, None)?;
        inactive.check_floor(active.floor())?;
        assert!(matches!(
            inactive.active_credential(),
            Err(IdentityError::ScopedDeviceInactive)
        ));
        assert!(matches!(
            active.check_floor(inactive.floor()),
            Err(IdentityError::ScopedGrantRollback)
        ));
        let conflicting = root.prepare_scoped_grant(&local, scope, &nonce, 1, None)?;
        assert!(matches!(
            conflicting.check_floor(active.floor()),
            Err(IdentityError::ScopedGrantRollback)
        ));
        root.revoke_device(profile_device.device_id())?;
        assert!(matches!(
            root.prepare_scoped_grant(&local, scope, &nonce, 3, None),
            Err(IdentityError::DeviceRevoked(_))
        ));
        Ok(())
    }
}
