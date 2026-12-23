//! Authenticated account-local introduction used by the existing recovery
//! ALPN. Establishing this stream does not create an ordinary room carrier.
use super::*;
use super::introduction::Introduction;
use super::session::{Purpose, SessionBinding, Side};

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct EstablishRouteHello {
    pub introductions: [Signed<Introduction>; 2],
    pub initiator: Side,
    pub challenge: Id,
}

impl VerifiedPolicy {
    pub fn check_establish_route(
        &self,
        hello: &EstablishRouteHello,
        endpoints: [Id; 2],
        wall: u64,
    ) -> Result<SessionBinding> {
        let [holder, other] = hello.introductions.each_ref();
        let leaves = [holder.data.member, other.data.member];
        if hello.challenge == [0; 32]
            || leaves[0] != self.holder.leaf
            || [holder.data.endpoint, other.data.endpoint] != endpoints
            || endpoints.contains(&[0; 32])
            || endpoints[0] == endpoints[1]
        {
            return Err(Error::Binding);
        }
        let request = holder.data.request;
        self.check_introduction(leaves[0], leaves[1], request, holder, wall)?;
        self.check_introduction(leaves[1], leaves[0], request, other, wall)?;
        Ok(SessionBinding {
            room: self.policy.room,
            genesis: self.policy.genesis,
            policy: self.digest,
            request,
            parent: self.policy.head,
            selected: wire::digest(b"room-recovery/1/live-introduction", &wire::encode(&hello.introductions, CAP)?),
            leaves,
            purpose: Purpose::EstablishRoute,
        })
    }

    pub fn exact_member(&self, leaf: Id) -> Result<Membership> {
        self.policy.members.iter().find(|row| row.leaf == leaf).copied().ok_or(Error::Binding)
    }
}
