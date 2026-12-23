//! Role-scoped opening from a replacement device to the retained holder.
//! The proof and a fresh TLS turn precede sharing either next direction.
use super::*;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CandidateHello {
    pub request: RequestId,
    pub room: Id,
    pub policy: Id,
    pub parent: Head,
    pub holder: Id,
    pub candidate: SuccessorLeafProof,
    pub package: Id,
    pub challenge: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CandidateOffer {
    pub intent: Signed<Intent>,
    pub package: Limited<u8, { wire::MAX_CONTROL }>,
    pub direction: crate::recovery_route_v1::ReadKey,
}

impl VerifiedPolicy {
    pub fn check_candidate_hello(
        &self,
        hello: &CandidateHello,
    ) -> Result<(SessionBinding, Membership)> {
        if hello.room != self.policy.room || hello.policy != self.digest
            || hello.parent != self.policy.head || hello.holder != self.holder.leaf
            || hello.request == [0; 16] || hello.package == [0; 32] || hello.challenge == [0; 32]
        {
            return Err(Error::Binding);
        }
        self.creator_selection(hello.request, &hello.candidate, hello.package)
    }

    pub fn creator_selection(
        &self,
        request: RequestId,
        proof: &SuccessorLeafProof,
        package: Id,
    ) -> Result<(SessionBinding, Membership)> {
        if request == [0; 16] || package == [0; 32] { return Err(Error::Binding); }
        let candidate = self.verify_creator_candidate(proof)?;
        let member = Membership {
            leaf: proof.leaf().data.id,
            device: proof.leaf().data.peer.device,
            floor: candidate.floor(),
        };
        let subject = (proof, package);
        let selected = wire::digest(b"room-recovery/1/candidate-selection", &wire::encode(&subject, CAP)?);
        Ok((SessionBinding {
            room: self.policy.room, genesis: self.policy.genesis, policy: self.digest,
            request, parent: self.policy.head, selected,
            leaves: [self.holder.leaf, member.leaf], purpose: Purpose::PrepareCreator,
        }, member))
    }
}
