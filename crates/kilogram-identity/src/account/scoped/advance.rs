use super::*;
use crate::DeviceIdentity;

const DOMAIN: &[u8] = b"kilogram:scoped-authority-advance:v1\0";
const PEER: &[u8] = b"kilogram:scoped-authority-advance-peer:v1\0";
const DEVICE: &[u8] = b"kilogram:scoped-authority-advance-device:v1\0";
const MAX_INTERVAL: u64 = 24 * 60 * 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedAdvanceFrontier {
    pub ordinal: u64,
    pub sequence: u64,
    pub event: [u8; 32],
}

/// One confirmed Direct pair. The two lanes and the existing role ordering
/// remain fixed, while each lane starts an independently bound next epoch.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedAdvanceClaim {
    pub scope: ScopedIdentityScope,
    pub wire: [[u8; 32]; 2],
    pub role: u8,
    pub previous_grants: [[u8; 32]; 2],
    pub next_grants: [[u8; 32]; 2],
    pub previous_epochs: [[u8; 32]; 2],
    pub next_epochs: [[u8; 32]; 2],
    pub frontier: [[ScopedAdvanceFrontier; 2]; 2],
    pub permissions: [[u8; 32]; 2],
    pub request: [u8; 16],
    pub not_before: u64,
    pub expires: u64,
}

impl ScopedAdvanceClaim {
    fn check(&self, before: [&VerifiedScopedGrant; 2], after: [&VerifiedScopedGrant; 2], wall: u64)
        -> Result<usize, IdentityError>
    {
        self.scope.validate()?;
        if self.scope.purpose != ScopedPurpose::Direct || self.role > 1 || self.request == [0; 16]
            || self.wire[0] == self.wire[1] || self.wire.contains(&[0; 32])
            || self.permissions.contains(&[0; 32])
            || self.previous_epochs[0] == self.previous_epochs[1] || self.previous_epochs.contains(&[0; 32])
            || self.next_epochs[0] == self.next_epochs[1] || self.next_epochs.contains(&[0; 32])
            || self.next_epochs.iter().any(|epoch| self.previous_epochs.contains(epoch))
            || self.frontier.iter().flatten().any(|entry| entry.event == [0; 32]
                || entry.sequence == u64::MAX || entry.ordinal == u64::MAX)
            || !(self.not_before..self.expires).contains(&wall)
            || self.expires - self.not_before > MAX_INTERVAL
        {
            return Err(IdentityError::ScopedGrantBinding);
        }
        let role = usize::from(self.role);
        for index in 0..2 {
            let former = before[index].floor();
            let successor = after[index].floor();
            before[index].check_pin(self.scope, former.authority)?;
            after[index].check_pin(self.scope, former.authority)?;
            let (old_device, _) = before[index].active_credential()?;
            let (new_device, _) = after[index].active_credential()?;
            if self.previous_grants[index] != former.digest || self.next_grants[index] != successor.digest
                || if index == role {
                    successor.revision <= former.revision
                        || old_device.device_id() == new_device.device_id()
                        || old_device.encryption_public_key() == new_device.encryption_public_key()
                } else {
                    former != successor
                }
            {
                return Err(IdentityError::ScopedGrantBinding);
            }
        }
        if before[0].floor().authority.as_bytes() >= before[1].floor().authority.as_bytes() {
            return Err(IdentityError::ScopedGrantBinding);
        }
        Ok(role)
    }

    fn signing_bytes(&self, domain: &[u8]) -> Result<Vec<u8>, IdentityError> {
        authority_signing_bytes(domain, self)
    }
}

impl AccountRootState {
    pub fn authorize_scoped_advance(
        &self, local_device: &DeviceCertificate, nonce: &ScopedAuthorityNonce, claim: &ScopedAdvanceClaim,
        before: [&VerifiedScopedGrant; 2], after: [&VerifiedScopedGrant; 2], wall: u64,
    ) -> Result<[u8; 64], IdentityError> {
        let role = claim.check(before, after, wall)?;
        let _lock = self.acquire_authority_write_lock()?;
        self.verify_scoped_local_device(local_device)?;
        let authority = self.derive_scoped_authority(claim.scope, nonce)?;
        before[role].check_pin(claim.scope, authority.account_id())?;
        Ok(authority.sign(&claim.signing_bytes(DOMAIN)?))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedAuthorityAdvance {
    claim: ScopedAdvanceClaim,
    authority_signature: [[u8; 32]; 2],
    peer_signature: [[u8; 32]; 2],
    successor_signature: [[u8; 32]; 2],
}

fn signature_parts(bytes: [u8; 64]) -> [[u8; 32]; 2] {
    let mut halves = [[0; 32]; 2];
    halves[0].copy_from_slice(&bytes[..32]);
    halves[1].copy_from_slice(&bytes[32..]);
    halves
}

impl ScopedAuthorityAdvance {
    pub fn approve_as_peer(
        claim: &ScopedAdvanceClaim, authority_signature: &[u8; 64],
        before: [&VerifiedScopedGrant; 2], after: [&VerifiedScopedGrant; 2],
        peer: &DeviceIdentity, wall: u64,
    ) -> Result<[u8; 64], IdentityError> {
        let role = claim.check(before, after, wall)?;
        before[role].floor().authority.verify(&claim.signing_bytes(DOMAIN)?, authority_signature)?;
        if before[1 - role].active_credential()?.0.device_id() != peer.device_id() {
            return Err(IdentityError::ScopedGrantBinding);
        }
        Ok(peer.sign(&claim.signing_bytes(PEER)?))
    }

    pub fn prove_successor(
        claim: &ScopedAdvanceClaim, before: [&VerifiedScopedGrant; 2], after: [&VerifiedScopedGrant; 2],
        successor: &DeviceIdentity, wall: u64,
    ) -> Result<[u8; 64], IdentityError> {
        let role = claim.check(before, after, wall)?;
        if after[role].active_credential()?.0.device_id() != successor.device_id() {
            return Err(IdentityError::ScopedGrantBinding);
        }
        Ok(successor.sign(&claim.signing_bytes(DEVICE)?))
    }

    pub fn assemble(
        claim: ScopedAdvanceClaim, authority: [u8; 64], peer: [u8; 64], successor: [u8; 64],
        before: [&VerifiedScopedGrant; 2], after: [&VerifiedScopedGrant; 2], wall: u64,
    ) -> Result<Self, IdentityError> {
        let proof = Self { claim, authority_signature: signature_parts(authority),
            peer_signature: signature_parts(peer), successor_signature: signature_parts(successor) };
        proof.verify(before, after, wall)?;
        Ok(proof)
    }

    pub fn claim(&self) -> &ScopedAdvanceClaim { &self.claim }

    pub fn endorsements(&self) -> [[u8; 64]; 3] {
        let join = |parts: &[[u8; 32]; 2]| {
            let mut signature = [0; 64];
            signature[..32].copy_from_slice(&parts[0]);
            signature[32..].copy_from_slice(&parts[1]);
            signature
        };
        [join(&self.authority_signature), join(&self.peer_signature), join(&self.successor_signature)]
    }

    pub fn verify(&self, before: [&VerifiedScopedGrant; 2], after: [&VerifiedScopedGrant; 2], wall: u64)
        -> Result<(), IdentityError>
    {
        let role = self.claim.check(before, after, wall)?;
        before[role].floor().authority.verify(&self.claim.signing_bytes(DOMAIN)?, &self.authority_signature.concat())?;
        before[1 - role].active_credential()?.0.device_id().verify(&self.claim.signing_bytes(PEER)?, &self.peer_signature.concat())?;
        after[role].active_credential()?.0.device_id().verify(&self.claim.signing_bytes(DEVICE)?, &self.successor_signature.concat())?;
        Ok(())
    }
}
