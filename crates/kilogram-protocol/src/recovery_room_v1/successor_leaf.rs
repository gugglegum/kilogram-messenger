//! Proof of the new physical leaf for a retained room authority. Room
//! membership remains a separate checked MLS and durable decision operation.
use super::*;

const SUCCESSOR_LEAF_DOMAIN: &[u8] = b"room-recovery/1/successor-leaf";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SuccessorLeafProof {
    leaf: Signed<wire::Leaf>,
    grant: Limited<u8, { kilogram_identity::MAX_SCOPED_GRANT_BYTES }>,
}

pub fn successor_leaf_id(grant: &VerifiedScopedGrant) -> Result<Id> {
    let floor = grant.floor();
    if floor.scope.purpose == ScopedPurpose::Direct || floor.revision < 2 {
        return Err(Error::Binding);
    }
    let (active, _) = grant.active_credential().map_err(|_| Error::Binding)?;
    let subject = (floor, *active.device_id().as_bytes());
    Ok(wire::digest(SUCCESSOR_LEAF_DOMAIN, &wire::encode(&subject, CAP)?))
}

impl SuccessorLeafProof {
    pub fn from_grant(leaf: Signed<wire::Leaf>, grant: &VerifiedScopedGrant) -> Result<Self> {
        if leaf.data.id != successor_leaf_id(grant)?
            || leaf.data.group != grant.floor().scope.id
            || leaf.data.peer != wire::scoped::peer(grant)?
        {
            return Err(Error::Binding);
        }
        Ok(Self {
            leaf,
            grant: Limited::new(grant.encode().map_err(|_| Error::Binding)?)?,
        })
    }

    pub fn leaf(&self) -> &Signed<wire::Leaf> {
        &self.leaf
    }

    pub fn grant(&self) -> &[u8] {
        &self.grant
    }

    pub(super) fn verify_reader_candidate(
        &self, kind: crate::channels_v1::Kind, room: Id, publisher: wire::Peer, prior: Membership,
    ) -> Result<VerifiedScopedGrant> {
        if kind != crate::channels_v1::Kind::Channel || self.leaf.data.peer == publisher {
            return Err(Error::Binding);
        }
        self.verify_against_prior(kind, room, publisher, prior)
    }

    pub(super) fn verify_against_prior(
        &self,
        kind: crate::channels_v1::Kind,
        room: Id,
        effective_creator: wire::Peer,
        prior: Membership,
    ) -> Result<VerifiedScopedGrant> {
        let next = kilogram_identity::ScopedGrant::decode(&self.grant).map_err(|_| Error::Binding)?;
        let floor = next.floor();
        if self.leaf.data.signature_key == [0; 32] {
            return Err(Error::Binding);
        }
        next.check_floor(prior.floor).map_err(|_| Error::Binding)?;
        if floor.revision <= prior.floor.revision
            || floor.scope.id != room
            || floor.scope.purpose != match kind {
                crate::channels_v1::Kind::Group => ScopedPurpose::Group,
                crate::channels_v1::Kind::Channel => ScopedPurpose::Channel,
            }
            || self.leaf.data.id == prior.leaf
            || self.leaf.data.id != successor_leaf_id(&next)?
            || self.leaf.data.peer != wire::scoped::peer(&next)?
        {
            return Err(Error::Binding);
        }
        kind.check_leaf(room, effective_creator, &self.leaf)?;
        Ok(next)
    }
}

impl VerifiedPolicy {
    pub fn verify_creator_candidate(&self, leaf: &SuccessorLeafProof) -> Result<VerifiedScopedGrant> {
        let kind = match self.policy.kind {
            Kind::Group => crate::channels_v1::Kind::Group,
            Kind::Channel => crate::channels_v1::Kind::Channel,
        };
        leaf.verify_against_prior(kind, self.policy.room, leaf.leaf.data.peer, self.creator)
    }

    pub fn check_creator_successor(
        &self,
        intent: &Signed<Intent>,
        leaf: &SuccessorLeafProof,
        parent: Head,
        roster: Id,
        key_package: Id,
    ) -> Result<CheckedIntent> {
        let next = self.verify_creator_candidate(leaf)?;
        if intent.data.new_leaf.leaf != leaf.leaf.data.id {
            return Err(Error::Binding);
        }
        self.check_intent(intent, &next, parent, roster, key_package)
    }
}

/// The exact cutover certificate needed to check a successor leaf on reopen.
/// The Owner still binds its prior policy and result to protected room state.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConfirmedCreatorLeaf {
    pub proof: SuccessorLeafProof,
    pub intent: Signed<Intent>,
    pub holder_stage: Signed<Stage>,
    pub candidate_stage: Signed<Stage>,
    pub decision: Signed<Decision>,
}

impl ConfirmedCreatorLeaf {
    pub fn check(
        &self,
        prior: &VerifiedPolicy,
        parent: Head,
        parent_roster: Id,
        durable_head: Head,
        durable_decision: Id,
    ) -> Result<VerifiedScopedGrant> {
        let checked = prior.check_creator_successor(
            &self.intent,
            &self.proof,
            parent,
            parent_roster,
            self.intent.data.key_package,
        )?;
        checked.check_stage(&self.holder_stage, &self.candidate_stage)?;
        if self.holder_stage.data.head != durable_head
            || checked.check_decision(&self.holder_stage.data, &self.decision)? != durable_decision
        {
            return Err(Error::Binding);
        }
        kilogram_identity::ScopedGrant::decode(&self.proof.grant).map_err(|_| Error::Binding)
    }

    pub fn carrier_leaf(
        &self,
        prior: &VerifiedPolicy,
        parent: Head,
        parent_roster: Id,
        durable_head: Head,
        durable_decision: Id,
    ) -> Result<wire::scoped::CarrierLeaf<'_>> {
        let grant = self.check(prior, parent, parent_roster, durable_head, durable_decision)?;
        let kind = match prior.policy.kind {
            Kind::Group => crate::channels_v1::Kind::Group,
            Kind::Channel => crate::channels_v1::Kind::Channel,
        };
        let leaf = self.proof.leaf();
        Ok(wire::scoped::CarrierLeaf::checked(
            leaf,
            grant,
            kind,
            leaf.data.peer,
        ))
    }
}
