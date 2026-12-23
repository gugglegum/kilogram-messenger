//! Independent rendezvous binding between two verified leaves of one room.
//! The issuer who introduced the leaves does not receive their direction keys.
use super::*;

const ROUTE: &[u8] = b"room-recovery/1/direction";
const ROUTE_READY: &[u8] = b"room-recovery/1/direction-ready";

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoomRoute {
    pub request: RequestId,
    pub room: Id,
    pub genesis: Id,
    pub policy: Id,
    pub revision: u64,
    pub head: Head,
    pub leaves: [Id; 2],
    pub routes: [Id; 2],
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReadyRoute {
    pub request: RequestId,
    pub route: Id,
    pub leaf: Id,
}

impl VerifiedPolicy {
    pub fn verify_route(&self, pair: [&Signed<RoomRoute>; 2]) -> Result<Id> {
        let value = &pair[0].data;
        if pair[1].data != *value { return Err(Error::Binding); }
        self.check_route_body(value)?;
        for (proof, leaf) in pair.into_iter().zip(value.leaves) {
            let member = self.policy.members.iter().find(|member| member.leaf == leaf)
                .ok_or(Error::Binding)?;
            proof.verify(member.device, ROUTE, CAP)?;
        }
        Ok(wire::digest(ROUTE, &wire::encode(value, CAP)?))
    }

    fn check_route_body(&self, value: &RoomRoute) -> Result<()> {
        if value.request == [0; 16]
            || value.room != self.policy.room
            || value.genesis != self.policy.genesis
            || value.policy != self.digest
            || value.revision != self.policy.revision
            || value.head != self.policy.head
            || value.leaves[0] >= value.leaves[1]
            || value.routes.contains(&[0; 32])
            || value.routes[0] == value.routes[1]
            || !value.leaves.contains(&self.holder.leaf)
        {
            return Err(Error::Binding);
        }
        if value.leaves.iter().any(|leaf| !self.policy.members.iter().any(|row| row.leaf == *leaf)) {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn verify_route_ready(
        &self,
        pair: [&Signed<RoomRoute>; 2],
        ready: [&Signed<ReadyRoute>; 2],
    ) -> Result<Id> {
        let digest = self.verify_route(pair)?;
        for (receipt, leaf) in ready.into_iter().zip(pair[0].data.leaves) {
            self.check_known_route_receipt(pair[0].data.request, digest, leaf, receipt)?;
        }
        Ok(digest)
    }

    pub fn check_route_receipt(
        &self,
        pair: [&Signed<RoomRoute>; 2],
        leaf: Id,
        receipt: &Signed<ReadyRoute>,
    ) -> Result<()> {
        let route = self.verify_route(pair)?;
        if !pair[0].data.leaves.contains(&leaf) {
            return Err(Error::Binding);
        }
        self.check_known_route_receipt(pair[0].data.request, route, leaf, receipt)
    }

    fn check_known_route_receipt(
        &self,
        request: RequestId,
        route: Id,
        leaf: Id,
        receipt: &Signed<ReadyRoute>,
    ) -> Result<()> {
        if receipt.data != (ReadyRoute { request, route, leaf }) {
            return Err(Error::Binding);
        }
        let member = self.policy.members.iter().find(|member| member.leaf == leaf)
            .ok_or(Error::Binding)?;
        receipt.verify(member.device, ROUTE_READY, CAP)
    }
}

impl VerifiedPolicy {
    pub fn sign_route(
        &self,
        signing: &kilogram_identity::DeviceIdentity,
        local: Id,
        value: &RoomRoute,
    ) -> Result<Signed<RoomRoute>> {
        self.check_route_body(value)?;
        if !value.leaves.contains(&local) || !self.policy.members.iter().any(|member| {
            member.leaf == local && &member.device == signing.device_id().as_bytes()
        }) {
            return Err(Error::Binding);
        }
        Signed::new(signing, ROUTE, value.clone(), CAP)
    }

    /// Issue only after the Owner reads back the peer direction and its own
    /// exact saved publication capability. There is no write authority grant.
    pub fn sign_route_ready(
        &self,
        signing: &kilogram_identity::DeviceIdentity,
        local: Id,
        pair: [&Signed<RoomRoute>; 2],
    ) -> Result<Signed<ReadyRoute>> {
        let route = self.verify_route(pair)?;
        let value = &pair[0].data;
        if !value.leaves.contains(&local) || !self.policy.members.iter().any(|member| {
            member.leaf == local && &member.device == signing.device_id().as_bytes()
        }) {
            return Err(Error::Binding);
        }
        Signed::new(signing, ROUTE_READY, ReadyRoute { request: value.request, route, leaf: local }, CAP)
    }
}
