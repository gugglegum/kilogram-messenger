//! Protected preparation material for one established relationship. The
//! export includes only the route directions and the scoped proofs.
use super::{RecoveryCardState, RecoveryContact, RecoveryPairAddress, ScopedRecoveryDescriptor};
use crate::StateError;
use kilogram_identity::{DeviceIdentity, MAX_SCOPED_GRANT_BYTES, ScopedGrant};
use kilogram_protocol::{
    groups_v1::{self as wire, Id, Limited, Signed},
    recovery_direct_v1::{Anchor, AnchorReady, Role},
    recovery_route_v1::ReadKey,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

const DIRECT_CAP: usize = 12 * 1024;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum PreparationTarget {
    Legacy(RecoveryPairAddress),
    Scoped(RecoveryPairAddress),
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PreparedDirect {
    slot: u8,
    target: PreparationTarget,
    anchor: Anchor,
    proofs: [Signed<Anchor>; 2],
    ready: [Signed<AnchorReady>; 2],
    scoped_grants: [Limited<u8, MAX_SCOPED_GRANT_BYTES>; 2],
    local_role: Role,
    routes: [ReadKey; 2],
    own_publisher: Id,
}

impl PreparedDirect {
    pub fn from_proofs(
        slot: u8,
        target: PreparationTarget,
        anchor: Anchor,
        proofs: [Signed<Anchor>; 2],
        ready: [Signed<AnchorReady>; 2],
        scoped_grants: [Limited<u8, MAX_SCOPED_GRANT_BYTES>; 2],
        local_role: Role,
        routes: [ReadKey; 2],
        mut own_publisher: zeroize::Zeroizing<Id>,
    ) -> Result<Self, StateError> {
        let value = Self {
            slot,
            target,
            anchor,
            proofs,
            ready,
            scoped_grants,
            local_role,
            routes,
            own_publisher: *own_publisher,
        };
        own_publisher.zeroize();
        value.validate()?;
        Ok(value)
    }

    pub fn anchor(&self) -> &Anchor {
        &self.anchor
    }

    pub fn slot(&self) -> u8 {
        self.slot
    }

    pub fn target(&self) -> PreparationTarget {
        self.target
    }

    pub fn role(&self) -> Role {
        self.local_role
    }

    pub fn verified_grant(&self, role: Role) -> Result<kilogram_identity::VerifiedScopedGrant, StateError> {
        let grant = ScopedGrant::decode(&self.scoped_grants[role.index()]).map_err(|_| invalid())?;
        if grant.floor() != self.anchor.initial.floors[role.index()] {
            return Err(invalid());
        }
        Ok(grant)
    }

    pub fn routes(&self) -> &[ReadKey; 2] {
        &self.routes
    }

    pub fn publisher(&self) -> zeroize::Zeroizing<Id> {
        zeroize::Zeroizing::new(self.own_publisher)
    }

    fn validate(&self) -> Result<(), StateError> {
        let [left, right] = self
            .scoped_grants
            .each_ref()
            .map(|bytes| ScopedGrant::decode(bytes).map_err(|_| invalid()));
        let grants = [left?, right?];
        let tag = self
            .anchor
            .verify(self.proofs.each_ref(), grants.each_ref())
            .map_err(|_| invalid())?;
        for role in [Role::Coordinator, Role::Partner] {
            let i = role.index();
            self.anchor
                .verify_ready(&self.ready[i], role, tag, &grants[i])
                .map_err(|_| invalid())?;
            let commitment = self.routes[i].commitment().map_err(|_| invalid())?;
            if self.anchor.routes[i] != commitment {
                return Err(invalid());
            }
        }
        if self.own_publisher == [0; 32]
            || self.routes[0].shares_material(&self.routes[1])
            || self.routes[self.local_role.index()].record_key()
                != DeviceIdentity::from_secret_bytes(self.own_publisher)
                    .device_id()
                    .as_bytes()
            || wire::encode(self, DIRECT_CAP)
                .map(|mut bytes| bytes.zeroize())
                .is_err()
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) fn validate_card(&self, card: &RecoveryContact) -> Result<(), StateError> {
        self.validate()?;
        if card.slot != self.slot
            || card.state != RecoveryCardState::Active
            || card.pending_scoped_card.is_some()
            || match self.target {
                PreparationTarget::Legacy(address) => {
                    card.scoped.is_some() || card.legacy != Some(address)
                }
                PreparationTarget::Scoped(address) => {
                    card.scoped != Some(address) || address.wire != self.anchor.initial.lanes
                }
            }
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) fn validate_descriptor(
        &self,
        descriptor: &ScopedRecoveryDescriptor,
    ) -> Result<(), StateError> {
        let local = self.local_role.index();
        let [own, peer] = [
            self.anchor.initial.floors[local],
            self.anchor.initial.floors[1 - local],
        ];
        if descriptor.scope != self.anchor.initial.scope
            || &descriptor.authority != own.authority.as_bytes()
            || descriptor.device_revision != own.revision
            || descriptor.inactive
            || descriptor.wire != Some(self.anchor.initial.lanes)
            || descriptor.peers.len() != 1
            || !descriptor.peers.iter().any(|entry| {
                entry.scope == peer.scope
                    && &entry.authority == peer.authority.as_bytes()
                    && entry.revision == peer.revision
                    && entry.digest == peer.digest
            })
            || match self.target {
                PreparationTarget::Legacy(address) => descriptor
                    .transition
                    .is_none_or(|old| old.legacy_wire != address.wire),
                PreparationTarget::Scoped(_) => false,
            }
        {
            return Err(invalid());
        }
        Ok(())
    }
}

impl Drop for PreparedDirect {
    fn drop(&mut self) {
        self.own_publisher.zeroize();
    }
}

fn invalid() -> StateError {
    StateError::VaultRecoveryAuthenticationFailed
}
