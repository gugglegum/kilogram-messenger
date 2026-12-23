//! Read-only query from a continuing member on its independent holder route.
//! The reply supplies change-of-creator evidence, never content or a carrier.
use super::*;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReaderHello {
    pub room: Id,
    pub policy: Id,
    pub holder: Id,
    pub reader: Id,
    pub confirmed_pair: Id,
    pub retained: Head,
    pub challenge: Id,
}

impl VerifiedPolicy {
    pub fn check_reader_hello(
        &self,
        hello: &ReaderHello,
        pair: [&Signed<RoomRoute>; 2],
        ready: [&Signed<ReadyRoute>; 2],
    ) -> Result<SessionBinding> {
        let body = &pair[0].data;
        if hello.room != self.policy.room || hello.policy != self.digest
            || hello.holder != self.holder.leaf || hello.reader == self.creator.leaf
            || hello.holder == hello.reader || hello.challenge == [0; 32]
            || hello.retained.id == [0; 32] || !body.leaves.contains(&hello.reader) || !body.leaves.contains(&hello.holder)
            || self.verify_route_ready(pair, ready)? != hello.confirmed_pair
        {
            return Err(Error::Binding);
        }
        self.exact_member(hello.reader)?;
        let fields = (hello.confirmed_pair, hello.retained);
        let selected = wire::digest(b"room-recovery/1/continuing-reader-query", &wire::encode(&fields, CAP)?);
        let mut request = [0; 16];
        request.copy_from_slice(&selected[..16]);
        if request == [0; 16] { return Err(Error::Binding); }
        Ok(SessionBinding {
            room: self.policy.room, genesis: self.policy.genesis, policy: self.digest,
            request, parent: self.policy.head, selected,
            leaves: [hello.holder, hello.reader], purpose: Purpose::ReaderReadback,
        })
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReaderDecision {
    pub proof: ConfirmedCreatorLeaf,
    pub canonical_commit: Limited<u8, { wire::MAX_CONTROL }>,
}

impl ReaderDecision {
    pub fn check(&self, policy: &VerifiedPolicy) -> Result<(Head, Id)> {
        let result = &self.proof;
        let parent = &result.intent.data;
        let checked = policy.check_creator_successor(&result.intent, &result.proof,
            parent.parent, parent.roster, parent.key_package)?;
        checked.check_stage(&result.holder_stage, &result.candidate_stage)?;
        if self.canonical_commit.is_empty()
            || wire::digest(b"kg/room-recovery/commit/v1", &self.canonical_commit) != result.holder_stage.data.commit
        {
            return Err(Error::Binding);
        }
        Ok((result.holder_stage.data.head, checked.check_decision(&result.holder_stage.data, &result.decision)?))
    }
}
