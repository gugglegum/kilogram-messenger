//! Holder introduction for a returning ordinary member. The live issuer
//! signs its own endpoint, and the Holder binds it to the admitted claim.
use super::*;

const ISSUER_ADDRESS: &[u8] = b"room-recovery/1/lost-member-live-issuer-address";
const HOLDER_INTRODUCTION: &[u8] = b"room-recovery/1/lost-member-holder-introduction";
const MAX_INTRODUCTION_AGE: u64 = 10 * 60;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberIssuerAddress {
    pub room: Id,
    pub policy: Id,
    pub revision: u64,
    pub previous: Id,
    pub request: RequestId,
    pub candidate: Id,
    pub issuer: Id,
    pub endpoint: Id,
    pub address: crate::recovery_route_v1::Address,
    pub issued: u64,
    pub expires: u64,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberIssuerIntroduction {
    pub issuer: Signed<LostMemberIssuerAddress>,
    holder: Signed<Id>,
}

/// A claim on this connection does not authorize room mutation or the next
/// connection. Every method receives its own current verified local policy.
impl VerifiedPolicy {
    fn check_lost_member_issuer_address(
        &self,
        value: &LostMemberIssuerAddress,
        subject: &LostMemberAdmission,
        admitted: &Signed<LostMemberClaim>,
        creator: Option<&ConfirmedCreatorLeaf>,
        wall: u64,
    ) -> Result<()> {
        let grant = self.verify_lost_member_claim(subject, admitted)?;
        let (candidate, _) = grant.active_credential().map_err(|_| Error::Binding)?;
        let holder = self.exact_member(self.policy.holder)?;
        if value.room != self.policy.room
            || value.policy != self.digest
            || value.revision != self.policy.revision
            || value.previous != subject.previous
            || value.previous == holder.leaf
            || value.request != subject.request
            || &value.candidate != candidate.device_id().as_bytes()
            || value.issuer != self.live_lost_member_issuer(creator)?
            || value.endpoint == [0; 32]
            || subject.endpoints.contains(&value.endpoint)
            || !(value.issued..value.expires).contains(&wall)
            || value.expires - value.issued > MAX_INTRODUCTION_AGE
        {
            return Err(Error::Binding);
        }
        value.address.validate_shape()
    }

    pub fn sign_lost_member_issuer_address(
        &self,
        value: LostMemberIssuerAddress,
        subject: &LostMemberAdmission,
        admitted: &Signed<LostMemberClaim>,
        creator: Option<&ConfirmedCreatorLeaf>,
        wall: u64,
        signer: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<LostMemberIssuerAddress>> {
        self.check_lost_member_issuer_address(&value, subject, admitted, creator, wall)?;
        if signer.device_id().as_bytes() != &value.issuer {
            return Err(Error::Binding);
        }
        Signed::new(signer, ISSUER_ADDRESS, value, CAP)
    }

    pub fn countersign_lost_member_introduction(
        &self,
        issuer: Signed<LostMemberIssuerAddress>,
        subject: &LostMemberAdmission,
        admitted: &Signed<LostMemberClaim>,
        creator: Option<&ConfirmedCreatorLeaf>,
        wall: u64,
        holder: &kilogram_identity::DeviceIdentity,
    ) -> Result<LostMemberIssuerIntroduction> {
        self.check_lost_member_issuer_address(&issuer.data, subject, admitted, creator, wall)?;
        issuer.verify(issuer.data.issuer, ISSUER_ADDRESS, CAP)?;
        if holder.device_id().as_bytes() != &self.exact_member(self.policy.holder)?.device {
            return Err(Error::Binding);
        }
        let exact_claim = wire::digest(HOLDER_INTRODUCTION, &wire::encode(&(admitted, &issuer), CAP)?);
        let holder = Signed::new(holder, HOLDER_INTRODUCTION, exact_claim, CAP)?;
        Ok(LostMemberIssuerIntroduction { issuer, holder })
    }

    pub fn verify_lost_member_introduction(
        &self,
        introduction: &LostMemberIssuerIntroduction,
        subject: &LostMemberAdmission,
        admitted: &Signed<LostMemberClaim>,
        creator: Option<&ConfirmedCreatorLeaf>,
        wall: u64,
    ) -> Result<()> {
        let issuer = &introduction.issuer;
        self.check_lost_member_issuer_address(&issuer.data, subject, admitted, creator, wall)?;
        issuer.verify(issuer.data.issuer, ISSUER_ADDRESS, CAP)?;
        let exact_claim = wire::digest(HOLDER_INTRODUCTION, &wire::encode(&(admitted, issuer), CAP)?);
        if introduction.holder.data != exact_claim {
            return Err(Error::Binding);
        }
        introduction.holder.verify(
            self.exact_member(self.policy.holder)?.device,
            HOLDER_INTRODUCTION,
            CAP,
        )
    }
}
