//! Room recovery catalogue material. A verified route can locate a holder
//! or reader but cannot supply an MLS key or grant a room role.
use super::{RecoveryCardState, RecoveryRoom, RecoveryRoomRole, ScopedRecoveryDescriptor};
use crate::StateError;
use kilogram_identity::ScopedPurpose;
use kilogram_protocol::{
    groups_v1::{self as wire, Id, Limited, Signed},
    recovery_room_v1 as room,
    recovery_route_v1::ReadKey,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const ROOM_CAP: usize = 16 * 1024;
const MAX_ROUTES: usize = 3;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PreparedRoomRoute {
    local_leaf: Id,
    pair: [Signed<room::RoomRoute>; 2],
    durable: [Signed<room::ReadyRoute>; 2],
    peer_read_key: ReadKey,
}

impl PreparedRoomRoute {
    pub fn from_proofs(
        local_leaf: Id,
        pair: [Signed<room::RoomRoute>; 2],
        durable: [Signed<room::ReadyRoute>; 2],
        peer_read_key: ReadKey,
        policy: &room::VerifiedPolicy,
    ) -> Result<Self, StateError> {
        let value = Self {
            local_leaf,
            pair,
            durable,
            peer_read_key,
        };
        value.verify(policy)?;
        Ok(value)
    }

    fn verify(&self, policy: &room::VerifiedPolicy) -> Result<Id, StateError> {
        let digest = policy
            .verify_route_ready(self.pair.each_ref(), self.durable.each_ref())
            .map_err(|_| invalid())?;
        let body = &self.pair[0].data;
        let own = body
            .leaves
            .iter()
            .position(|leaf| leaf == &self.local_leaf)
            .ok_or_else(invalid)?;
        if self.peer_read_key.commitment().map_err(|_| invalid())? != body.routes[1 - own] {
            return Err(invalid());
        }
        Ok(digest)
    }

    pub(crate) fn route_digest(&self) -> Result<Id, StateError> {
        let body = wire::encode(&self.pair[0].data, ROOM_CAP).map_err(|_| invalid())?;
        Ok(wire::digest(b"room-recovery/1/direction", &body))
    }

    pub fn binding(&self) -> &room::RoomRoute {
        &self.pair[0].data
    }

    pub fn peer_read_key(&self) -> &ReadKey {
        &self.peer_read_key
    }

    pub fn peer(&self) -> Result<Id, StateError> {
        self.pair[0]
            .data
            .leaves
            .into_iter()
            .find(|leaf| leaf != &self.local_leaf)
            .ok_or_else(invalid)
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PreparedRoom {
    local_leaf: Id,
    policy: Signed<room::Policy>,
    receipts: Limited<Signed<room::PolicyReceipt>, { wire::MEMBERS }>,
    routes: Limited<PreparedRoomRoute, MAX_ROUTES>,
}

impl PreparedRoom {
    pub fn from_proofs(
        saved: &RecoveryRoom,
        policy: Signed<room::Policy>,
        receipts: Limited<Signed<room::PolicyReceipt>, { wire::MEMBERS }>,
        routes: Vec<PreparedRoomRoute>,
    ) -> Result<Self, StateError> {
        let local_leaf = saved.leaf.ok_or_else(invalid)?;
        if !(1..=MAX_ROUTES).contains(&routes.len()) {
            return Err(invalid());
        }
        let mut routes = routes
            .into_iter()
            .map(|route| Ok((route.peer()?, route)))
            .collect::<Result<Vec<_>, StateError>>()?;
        routes.sort_by_key(|(peer, _)| *peer);
        let routes = routes.into_iter().map(|(_, route)| route).collect();
        let value = Self {
            local_leaf,
            policy,
            receipts,
            routes: Limited::new(routes).map_err(|_| invalid())?,
        };
        value.verify_catalogue(saved)?;
        Ok(value)
    }

    pub fn room(&self) -> Id {
        self.policy.data.room
    }

    pub fn policy(&self) -> &Signed<room::Policy> {
        &self.policy
    }

    pub fn receipts(&self) -> &[Signed<room::PolicyReceipt>] {
        &self.receipts
    }

    pub fn routes(&self) -> &[PreparedRoomRoute] {
        &self.routes
    }

    pub(crate) fn verify_descriptor(&self, descriptor: &ScopedRecoveryDescriptor) -> Result<(), StateError> {
        let policy = &self.policy.data;
        let local = policy.members.iter().find(|member| member.leaf == self.local_leaf)
            .ok_or_else(invalid)?;
        if descriptor.inactive
            || local.floor.scope != descriptor.scope
            || local.floor.authority.as_bytes() != &descriptor.authority
            || local.floor.revision != descriptor.device_revision
        {
            return Err(invalid());
        }
        for member in policy.members.iter().filter(|member| member.leaf != self.local_leaf) {
            if !descriptor.peers.iter().any(|pin| pin.scope == member.floor.scope
                && &pin.authority == member.floor.authority.as_bytes()
                && pin.revision == member.floor.revision
                && pin.digest == member.floor.digest)
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    pub(crate) fn verify_catalogue(&self, saved: &RecoveryRoom) -> Result<(), StateError> {
        let canonical = &self.policy.data;
        let purpose = if saved.channel {
            ScopedPurpose::Channel
        } else {
            ScopedPurpose::Group
        };
        let kind = if saved.channel {
            room::Kind::Channel
        } else {
            room::Kind::Group
        };
        let role = match (saved.channel, canonical.creator == self.local_leaf) {
            (true, true) => RecoveryRoomRole::Publisher,
            (true, false) => RecoveryRoomRole::Reader,
            (false, true) => RecoveryRoomRole::Creator,
            (false, false) => RecoveryRoomRole::Member,
        };
        if saved.state != RecoveryCardState::Active
            || saved.leaf != Some(self.local_leaf)
            || saved.role != Some(role)
            || canonical.room != saved.room
            || canonical.genesis != saved.genesis_digest
            || saved.head != canonical.head
            || canonical.kind != kind
            || self.routes.is_empty()
            || saved
                .scoped
                .is_none_or(|scope| scope.id != saved.room || scope.purpose != purpose)
        {
            return Err(invalid());
        }
        let pinned = canonical
            .members
            .iter()
            .find(|member| member.leaf == self.local_leaf)
            .ok_or_else(invalid)?;
        if Some(pinned.floor.scope) != saved.scoped {
            return Err(invalid());
        }
        // The signed and receipted roster is the old pinned basis. A later
        // holder or candidate still needs to prove the current room lineage.
        let policy = room::Policy::verify(
            &self.policy,
            &self.receipts,
            &canonical.members,
            canonical.creator,
            canonical.roster,
        )
        .map_err(|_| invalid())?;
        let mut previous = None;
        for route in &*self.routes {
            if route.local_leaf != self.local_leaf {
                return Err(invalid());
            }
            route.verify(&policy)?;
            let peer = route.peer()?;
            if previous.is_some_and(|earlier| earlier >= peer) {
                return Err(invalid());
            }
            previous = Some(peer);
        }
        let _bytes = Zeroizing::new(wire::encode(self, ROOM_CAP).map_err(|_| invalid())?);
        Ok(())
    }
}

fn invalid() -> StateError {
    StateError::VaultRecoveryAuthenticationFailed
}
