//! A surviving member validates this alongside the ordinary creator-signed
//! Transition. It is also sufficient to retain the authorization on reopen.
use super::*;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberTransition {
    pub policy: Signed<Policy>,
    pub receipts: Limited<Signed<PolicyReceipt>, { wire::MEMBERS }>,
    pub prior_creator: Option<ConfirmedCreatorLeaf>,
    pub member: LostMemberCommitProof,
}

impl std::fmt::Debug for LostMemberTransition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("LostMemberTransition").finish_non_exhaustive()
    }
}

impl LostMemberTransition {
    pub fn checked_policy(&self) -> Result<VerifiedPolicy> {
        let body = &self.policy.data;
        Policy::verify(&self.policy, &self.receipts, &body.members, body.creator, body.roster)
    }

    pub fn verify(&self, genesis: Id, kind: crate::channels_v1::Kind, creator: wire::Peer,
        transition: &wire::Transition) -> Result<Id> {
        let body = &self.policy.data;
        let checkpoint = &self.member.checkpoint.data;
        let stage = &self.member.issuer_stage.data;
        let verified = self.checked_policy()?;
        let (_, issuer) = verified.check_lost_member_checkpoint(&self.member.checkpoint, self.prior_creator.as_ref())?;
        if body.genesis != genesis || body.room != transition.group || creator != issuer
            || body.kind != match kind {
                crate::channels_v1::Kind::Group => Kind::Group,
                crate::channels_v1::Kind::Channel => Kind::Channel,
            }
            || checkpoint.head != transition.parent || stage.child != transition.head
            || checkpoint.roster != transition.previous_roster || self.member.after != transition.roster
        {
            return Err(Error::Binding);
        }
        self.member.verify_commit(&verified, self.prior_creator.as_ref(), &transition.commit)
    }
}
