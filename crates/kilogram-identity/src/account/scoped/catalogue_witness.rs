//! Second, independently kept signed witness of a V2 catalogue publication.
use super::*;

const MARKER: &[u8] = b"KGCATALOGUE-WITNESS2\0";
const DOMAIN: &[u8] = b"kilogram:scoped-catalogue:publication/v2\0";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Binding {
    root: AccountId,
    package: [u8; 32],
    authority_revision: u64,
    catalogue_revision: u64,
    catalogue: [u8; 32],
    membership: [u8; 32],
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedCatalogueWitness {
    binding: Binding,
    signature: [[u8; 32]; 2],
}

impl ScopedCatalogueWitness {
    pub fn recognizes(raw: &[u8]) -> bool {
        raw.starts_with(MARKER)
    }

    pub fn encode(&self) -> Result<Vec<u8>, IdentityError> {
        self.verify()?;
        Ok([MARKER, &postcard::to_allocvec(self)?].concat())
    }

    pub fn decode(raw: &[u8]) -> Result<Self, IdentityError> {
        if raw.len() > 512 {
            return Err(IdentityError::ScopedRecoveryMismatch);
        }
        let body = raw
            .strip_prefix(MARKER)
            .ok_or(IdentityError::ScopedRecoveryMismatch)?;
        let witness: Self = postcard::from_bytes(body)?;
        if witness.encode()? != raw {
            return Err(IdentityError::ScopedRecoveryMismatch);
        }
        witness.verify()?;
        Ok(witness)
    }

    fn verify(&self) -> Result<(), IdentityError> {
        let binding = &self.binding;
        if binding.catalogue_revision == 0
            || [binding.package, binding.catalogue, binding.membership].contains(&[0; 32])
        {
            return Err(IdentityError::ScopedRecoveryMismatch);
        }
        binding.root.verify(
            &authority_signing_bytes(DOMAIN, binding)?,
            &self.signature.concat(),
        )
    }

    pub fn publication(
        &self,
        root: &AccountRootRecoveryWitness,
        package: Option<&AccountRootRecoveryPackage>,
    ) -> Result<(u64, [u8; 32]), IdentityError> {
        self.verify()?;
        root.verify()?;
        if self.binding.root != root.account_id()
            || &self.binding.package != root.package_id()
            || self.binding.authority_revision != root.authority_revision()
        {
            return Err(IdentityError::ScopedRecoveryMismatch);
        }
        if let Some(package) = package {
            root.verify_package(package)?;
            if self.binding.membership != membership_digest(package)? {
                return Err(IdentityError::ScopedRecoveryMismatch);
            }
        }
        Ok((self.binding.catalogue_revision, self.binding.catalogue))
    }
}

impl AccountRootState {
    pub fn witness_scoped_catalogue(
        &self,
        package: &AccountRootRecoveryPackage,
        revision: u64,
        digest: [u8; 32],
    ) -> Result<ScopedCatalogueWitness, IdentityError> {
        let _lock = self.acquire_authority_write_lock()?;
        let (current, _) = self.capture_recovery_unlocked()?;
        if &current != package || revision == 0 || digest == [0; 32] {
            return Err(IdentityError::ScopedRecoveryMismatch);
        }
        let binding = Binding {
            root: current.account_id(),
            package: current.package_id()?,
            authority_revision: current.authority_revision(),
            catalogue_revision: revision,
            catalogue: digest,
            membership: membership_digest(&current)?,
        };
        let raw = self
            .identity
            .sign(&authority_signing_bytes(DOMAIN, &binding)?);
        let (first, last) = raw.split_at(32);
        Ok(ScopedCatalogueWitness {
            binding,
            signature: [
                first
                    .try_into()
                    .map_err(|_| IdentityError::ScopedRecoveryMismatch)?,
                last.try_into()
                    .map_err(|_| IdentityError::ScopedRecoveryMismatch)?,
            ],
        })
    }
}

fn membership_digest(package: &AccountRootRecoveryPackage) -> Result<[u8; 32], IdentityError> {
    let bytes = postcard::to_allocvec(&package.conversation_memberships())?;
    Ok(blake3::derive_key(
        "Kilogram recovery catalogue membership map v2",
        &bytes,
    ))
}
