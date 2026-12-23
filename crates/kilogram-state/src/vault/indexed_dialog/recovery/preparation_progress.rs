//! Protected bounded preparation for one former Direct conversation.
use super::*;
use crate::{RecoveryPairAddress, ScopedRecoveryPeerPin, ScopedRecoveryTransition};
use kilogram_identity::{ScopedAuthorityFloor, ScopedGrant, VerifiedScopedGrant};
use kilogram_protocol::{
    groups_v1::{self as wire, Signed},
    recovery_direct_v1::{
        Anchor, AnchorReady, CarrierPreparation, PreparationGrant, PreparationReport, Role,
    },
};
use zeroize::Zeroize;

const CAP: usize = 20 * 1024;
const ROLES: [Role; 2] = [Role::Coordinator, Role::Partner];

#[derive(Clone, Serialize, Deserialize)]
pub struct PreparationProgress {
    slot: u8,
    target: PreparationTarget,
    carrier: CarrierPreparation,
    role: Role,
    keys: ScopedPairKeys,
    publisher: Id,
    grants: [Option<PreparationGrant>; 2],
    approval: [Option<Signed<Anchor>>; 2],
    ready: [Option<Signed<AnchorReady>>; 2],
    peer_completed: bool,
    peer_observed_ours: bool,
}

impl Drop for PreparationProgress {
    fn drop(&mut self) {
        self.publisher.zeroize();
    }
}

impl PreparationProgress {
    pub fn new(
        slot: u8,
        target: PreparationTarget,
        carrier: CarrierPreparation,
        role: Role,
        keys: ScopedPairKeys,
        own: PreparationGrant,
        publisher: Zeroizing<Id>,
    ) -> Result<Self> {
        let address = match target {
            PreparationTarget::Legacy(address) | PreparationTarget::Scoped(address) => address,
        };
        let grant = read_grant(&own)?;
        let cert = grant.active_credential().map_err(|_| bad_proof())?.0;
        if usize::from(slot) >= contacts::MAX_RELATIONSHIPS
            || carrier.selected_lanes != address.wire
            || grant.floor().scope != carrier.terms.scope
            || cert.device_id() != keys.signing().device_id()
            || cert.encryption_public_key() != keys.encryption().public_key()
        {
            return Err(bad_proof());
        }
        carrier.check().map_err(|_| bad_proof())?;
        own.verify_publisher(&publisher).map_err(|_| bad_proof())?;
        let mut grants = [None, None];
        grants[role.index()] = Some(own);
        Ok(Self {
            slot,
            target,
            carrier,
            role,
            keys,
            publisher: *publisher,
            grants,
            approval: [None, None],
            ready: [None, None],
            peer_completed: false,
            peer_observed_ours: false,
        })
    }

    pub fn carrier(&self) -> &CarrierPreparation {
        &self.carrier
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub(super) fn own_scoped_keys(&self) -> ScopedPairKeys {
        self.keys.clone()
    }

    pub fn target(&self) -> PreparationTarget {
        self.target
    }

    pub fn slot(&self) -> u8 {
        self.slot
    }

    pub fn peer_completed(&self) -> bool {
        self.peer_completed
    }

    pub fn peer_observed_ours(&self) -> bool {
        self.peer_observed_ours
    }

    pub fn stamp(&self) -> Result<Id> {
        let raw = Zeroizing::new(runtime2::packed(self, CAP)?);
        Ok(wire::digest(
            b"direct-recovery/preparation-local-cas/v1",
            &raw,
        ))
    }

    pub(super) fn check_scoped_floors(&self, floors: [ScopedAuthorityFloor; 2]) -> Result<()> {
        for (grant, expected) in self.grants.each_ref().into_iter().zip(floors) {
            if let Some(grant) = grant {
                if read_grant(grant)?.floor() != expected {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(())
    }

    pub(super) fn check_successor(&self, before: &Self) -> Result<()> {
        if self.slot != before.slot
            || self.target != before.target
            || self.carrier != before.carrier
            || self.role != before.role
            || before.peer_completed && !self.peer_completed
            || before.peer_observed_ours && !self.peer_observed_ours
            || self.publisher != before.publisher
            || self.keys.signing().device_id() != before.keys.signing().device_id()
            || self.keys.encryption().public_key() != before.keys.encryption().public_key()
            || self.keys.authority_nonce()?.protected_bytes()
                != before.keys.authority_nonce()?.protected_bytes()
        {
            return Err(Error::Conflict);
        }
        for role in 0..2 {
            require_retained(&before.grants[role], &self.grants[role])?;
            require_retained(&before.approval[role], &self.approval[role])?;
            require_retained(&before.ready[role], &self.ready[role])?;
        }
        Ok(())
    }

    pub(super) fn check_complete(&self, ready: &ReadyDirect) -> Result<()> {
        let actual = self.finalized()?.ok_or_else(bad_proof)?;
        if &actual != ready {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    fn complete_inputs(&self) -> Result<[&PreparationGrant; 2]> {
        let [a, b] = self
            .grants
            .each_ref()
            .map(|value| value.as_ref().ok_or_else(bad_proof));
        Ok([a?, b?])
    }

    /// The stored reports follow the old carrier role order. Recovery
    /// roles follow the same scoped authority order as the successor pair.
    fn inputs(&self) -> Result<(Anchor, [VerifiedScopedGrant; 2], [usize; 2])> {
        let material = self.complete_inputs()?;
        let [a, b] = material.map(read_grant);
        let (a, b) = (a?, b?);
        let (grants, old_roles) = if a.floor().authority.as_bytes() < b.floor().authority.as_bytes()
        {
            ([a, b], [0, 1])
        } else {
            ([b, a], [1, 0])
        };
        let anchor = self
            .carrier
            .anchor(old_roles.map(|old| material[old]))
            .map_err(|_| bad_proof())?;
        Ok((anchor, grants, old_roles))
    }

    pub fn review(&self) -> Result<Option<Id>> {
        if self.grants.iter().any(Option::is_none) {
            return Ok(None);
        }
        let (anchor, _, _) = self.inputs()?;
        let raw = wire::encode(&anchor, CAP).map_err(|_| bad_proof())?;
        Ok(Some(wire::digest(
            b"direct-recovery/preparation-review/v1",
            &raw,
        )))
    }

    pub fn approve(&mut self, shown: Id) -> Result<()> {
        if self.review()? != Some(shown) {
            return Err(Error::Conflict);
        }
        let (anchor, _, _) = self.inputs()?;
        let vote = anchor.sign(&self.keys.signing()).map_err(|_| bad_proof())?;
        retain(&mut self.approval[self.role.index()], vote)
    }

    pub fn can_discard(&self) -> bool {
        // The peer may have durably acknowledged a vote that left us. It
        // cannot complete with a replacement request or changed key material.
        !self.local_approved()
    }

    pub fn local_approved(&self) -> bool {
        self.approval[self.role.index()].is_some()
    }

    /// Validate the complete update before assigning the candidate to a
    /// stored slot. The Owner separately authenticates the old carrier and
    /// the exact peer floor for an already Scoped pair.
    pub fn merge(&mut self, peer: PreparationReport) -> Result<Option<ReadyDirect>> {
        let i = self.role.index();
        let j = 1 - i;
        if peer.observed_peer_complete && !peer.complete
            || peer.complete && (peer.ready.is_none() || self.ready[i].is_none())
        {
            return Err(bad_proof());
        }
        retain(&mut self.grants[j], peer.grant)?;
        let (anchor, grants, old_roles) = self.inputs()?;
        let local = usize::from(old_roles[0] != i);
        let remote = 1 - local;
        if let Some(vote) = peer.approval {
            // Before the local approval, check the candidate peer's exact
            // scoped vote alone, without generating a local signature.
            anchor
                .verify_approval(&vote, ROLES[remote], &grants[remote])
                .map_err(|_| bad_proof())?;
            retain(&mut self.approval[j], vote)?;
        }
        let [Some(a), Some(b)] = old_roles.map(|old| self.approval[old].as_ref()) else {
            if peer.ready.is_some() {
                return Err(bad_proof());
            }
            return Ok(None);
        };
        let digest = anchor
            .verify([a, b], grants.each_ref())
            .map_err(|_| bad_proof())?;
        let local = anchor
            .ready(&self.keys.signing(), ROLES[local], digest)
            .map_err(|_| bad_proof())?;
        retain(&mut self.ready[i], local)?;
        if let Some(ready) = peer.ready {
            anchor
                .verify_ready(&ready, ROLES[remote], digest, &grants[remote])
                .map_err(|_| bad_proof())?;
            retain(&mut self.ready[j], ready)?;
        }
        self.peer_completed |= peer.complete;
        self.peer_observed_ours |= peer.observed_peer_complete;
        self.finalized()
    }

    fn finalized(&self) -> Result<Option<ReadyDirect>> {
        if self.ready.iter().any(Option::is_none) {
            return Ok(None);
        }
        let (anchor, grants, old_roles) = self.inputs()?;
        let [Some(a), Some(b)] = old_roles.map(|old| self.ready[old].as_ref()) else {
            return Err(bad_proof());
        };
        let [Some(first), Some(second)] = old_roles.map(|old| self.approval[old].as_ref()) else {
            return Err(bad_proof());
        };
        let digest = anchor
            .verify([first, second], grants.each_ref())
            .map_err(|_| bad_proof())?;
        let proofs = [first.clone(), second.clone()];
        let local = usize::from(old_roles[0] != self.role.index());
        let ready = [a.clone(), b.clone()];
        let [own, remote] = [grants[local].floor(), grants[1 - local].floor()];
        let transition = match self.target {
            PreparationTarget::Legacy(RecoveryPairAddress { wire, .. }) => {
                Some(ScopedRecoveryTransition {
                    legacy_wire: wire,
                    intent: digest,
                })
            }
            PreparationTarget::Scoped(_) => None,
        };
        let material = self.complete_inputs()?;
        let material = old_roles.map(|old| material[old]);
        let proof = PreparedDirect::from_proofs(
            self.slot,
            self.target,
            anchor,
            proofs,
            ready,
            material.map(|value| value.grant.clone()),
            ROLES[local],
            material.map(|value| value.read.clone()),
            Zeroizing::new(self.publisher),
        )
        .map_err(|_| bad_proof())?;
        Ok(Some(ReadyDirect {
            proof,
            descriptor: ScopedRecoveryDescriptor {
                scope: own.scope,
                authority: *own.authority.as_bytes(),
                device_revision: own.revision,
                inactive: false,
                derivation_nonce: *self.keys.authority_nonce()?.protected_bytes(),
                peers: vec![ScopedRecoveryPeerPin {
                    scope: remote.scope,
                    authority: *remote.authority.as_bytes(),
                    revision: remote.revision,
                    digest: remote.digest,
                }],
                wire: Some(self.carrier.terms.lanes),
                transition,
            },
        }))
    }

    pub fn report(&self) -> Result<PreparationReport> {
        let i = self.role.index();
        Ok(PreparationReport {
            grant: self.grants[i].as_ref().ok_or_else(bad_proof)?.clone(),
            approval: self.approval[i].clone(),
            ready: self.ready[i].clone(),
            complete: self.ready.iter().all(Option::is_some),
            observed_peer_complete: self.peer_completed,
        })
    }
}

fn retain<T: Eq>(slot: &mut Option<T>, value: T) -> Result<()> {
    if slot.as_ref().is_some_and(|prior| prior != &value) {
        return Err(Error::Conflict);
    }
    *slot = Some(value);
    Ok(())
}

fn require_retained<T: Eq>(before: &Option<T>, current: &Option<T>) -> Result<()> {
    if before.is_some() && before != current {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn read_grant(value: &PreparationGrant) -> Result<VerifiedScopedGrant> {
    ScopedGrant::decode(&value.grant).map_err(|_| bad_proof())
}

fn bad_proof() -> Error {
    Error::PolicyRejected("invalid Direct recovery preparation proof")
}

#[cfg(test)]
mod tests {
    use super::*;
    use kilogram_identity::{
        AccountRootState, DeviceCapability, DeviceEncryptionIdentity, DeviceIdentity,
        ScopedAuthorityNonce, ScopedIdentityScope, ScopedPurpose,
    };
    use kilogram_protocol::{
        groups_v1::Limited, recovery_direct_v1::PreparationTerms, recovery_route_v1::ReadKey,
    };

    fn synthetic_grant(
        root: &std::path::Path,
        scope: ScopedIdentityScope,
    ) -> std::result::Result<(VerifiedScopedGrant, ScopedPairKeys), Box<dyn std::error::Error>>
    {
        let account = AccountRootState::create(root)?;
        let device = DeviceIdentity::generate()?;
        let encryption = DeviceEncryptionIdentity::generate()?;
        let cert = account.issue_device_certificate(
            device.device_id(),
            encryption.public_key(),
            &DeviceCapability::MESSAGING,
        )?;
        let nonce = ScopedAuthorityNonce::generate()?;
        let signing = DeviceIdentity::generate()?;
        let encryption = DeviceEncryptionIdentity::generate()?;
        let grant = account.prepare_scoped_grant(
            &cert,
            scope,
            &nonce,
            1,
            Some((signing.device_id(), encryption.public_key())),
        )?;
        let keys = ScopedPairKeys::from_devices(&signing, &encryption, *nonce.protected_bytes());
        Ok((grant, keys))
    }

    #[test]
    fn legacy_preparation_binds_reverse_carrier_and_recovery_roles()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let scope = ScopedIdentityScope {
            purpose: ScopedPurpose::Direct,
            id: [31; 32],
            incarnation: [32; 32],
        };
        let first = synthetic_grant(&root.path().join("first"), scope)?;
        let second = synthetic_grant(&root.path().join("second"), scope)?;
        let [(old_a, keys_a), (old_b, keys_b)] =
            if first.0.floor().authority.as_bytes() > second.0.floor().authority.as_bytes() {
                [first, second]
            } else {
                [second, first]
            };
        let wire = [[11; 32], [12; 32]];
        let carrier = CarrierPreparation {
            selected_lanes: wire,
            selected_epochs: [[13; 32], [14; 32]],
            terms: PreparationTerms {
                request: [15; 16],
                pair: [16; 32],
                scope,
                generation: 0,
                checkpoint: [17; 32],
                lanes: [[18; 32], [19; 32]],
                epochs: [[20; 32], [21; 32]],
            },
        };
        let build =
            |role: Role,
             grant: &VerifiedScopedGrant,
             keys: ScopedPairKeys|
             -> std::result::Result<PreparationProgress, Box<dyn std::error::Error>> {
                let publisher = DeviceIdentity::generate()?;
                let read = ReadKey::new(
                    *publisher.device_id().as_bytes(),
                    [22 + role.index() as u8; 32],
                )?;
                Ok(PreparationProgress::new(
                    role.index() as u8,
                    PreparationTarget::Legacy(RecoveryPairAddress {
                        card: [23 + role.index() as u8; 32],
                        wire,
                    }),
                    carrier,
                    role,
                    keys,
                    PreparationGrant {
                        grant: Limited::new(grant.encode()?)?,
                        read,
                    },
                    Zeroizing::new(publisher.secret_bytes()),
                )?)
            };
        let mut a = build(Role::Coordinator, &old_a, keys_a)?;
        let mut b = build(Role::Partner, &old_b, keys_b)?;
        a.merge(b.report()?)?;
        b.merge(a.report()?)?;
        let review = a.review()?.ok_or_else(bad_proof)?;
        assert_eq!(b.review()?, Some(review));
        a.approve(review)?;
        b.approve(review)?;
        b.merge(a.report()?)?;
        a.merge(b.report()?)?;
        let b_ready = b.merge(a.report()?)?.ok_or_else(bad_proof)?;
        let a_ready = a.merge(b.report()?)?.ok_or_else(bad_proof)?;
        assert!(a_ready.proof.role() == Role::Partner);
        assert!(b_ready.proof.role() == Role::Coordinator);
        assert!(a_ready.proof.anchor() == b_ready.proof.anchor());
        assert_eq!(a_ready.proof.anchor().initial.floors[0], old_b.floor());
        assert_eq!(b_ready.proof.anchor().initial.floors[1], old_a.floor());
        assert!(a.peer_completed() && b.peer_completed());
        assert!(a.peer_observed_ours());
        Ok(())
    }
}
