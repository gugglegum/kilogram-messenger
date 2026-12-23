//! Pre-admission for an ordinary returning room member. The member releases
//! its scoped claim only after the actual expected room peer signs the turn.
use super::*;
use zeroize::Zeroizing;

const HOLDER_ADMISSION: &[u8] = b"room-recovery/1/lost-member-holder-admission";
const ADMISSION_EXPORTER: &[u8] = b"kilogram-room-recovery/1/ordinary-member-probe";

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum LostMemberProbePeer {
    Holder,
    Issuer,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberProbe {
    pub room: Id,
    pub policy: Id,
    pub previous: Id,
    pub request: RequestId,
    pub peer: LostMemberProbePeer,
    pub challenge: Id,
}

impl LostMemberProbe {
    /// Connection endpoints are in candidate/responder order on both sides.
    /// The caller obtains exporter bytes directly from this TLS connection.
    pub fn exporter_context(&self, endpoints: [Id; 2], response_challenge: Id) -> Result<Vec<u8>> {
        if self.room == [0; 32]
            || self.policy == [0; 32]
            || self.previous == [0; 32]
            || self.request == [0; 16]
            || self.challenge == [0; 32]
            || response_challenge == [0; 32]
            || self.challenge == response_challenge
            || endpoints.contains(&[0; 32])
            || endpoints[0] == endpoints[1]
        {
            return Err(Error::Binding);
        }
        wire::encode(&(ADMISSION_EXPORTER, self, endpoints, response_challenge), CAP)
    }

    pub fn admission(
        &self,
        endpoints: [Id; 2],
        response_challenge: Id,
        exporter: Zeroizing<Id>,
    ) -> Result<LostMemberAdmission> {
        let context = self.exporter_context(endpoints, response_challenge)?;
        if *exporter == [0; 32] {
            return Err(Error::Binding);
        }
        let mut digest = blake3::Hasher::new_derive_key("kilogram ordinary room recovery turn/v1");
        digest.update(&context);
        digest.update(exporter.as_slice());
        Ok(LostMemberAdmission {
            room: self.room,
            policy: self.policy,
            previous: self.previous,
            request: self.request,
            endpoints,
            challenges: [self.challenge, response_challenge],
            exporter: *digest.finalize().as_bytes(),
        })
    }
}

impl VerifiedPolicy {
    /// The holder's signature proves its role to the prepared candidate. It
    /// gives no right to sign the issuer's checkpoint or stage.
    pub fn sign_lost_member_holder_admission(
        &self,
        turn: LostMemberAdmission,
        signer: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<LostMemberAdmission>> {
        self.check_lost_member_admission(&turn)?;
        let holder = self.exact_member(self.policy.holder)?;
        if turn.previous == holder.leaf || signer.device_id().as_bytes() != &holder.device {
            return Err(Error::Binding);
        }
        Signed::new(signer, HOLDER_ADMISSION, turn, CAP)
    }

    pub fn verify_lost_member_holder_admission(
        &self,
        expected: &LostMemberAdmission,
        proof: &Signed<LostMemberAdmission>,
    ) -> Result<()> {
        self.check_lost_member_admission(expected)?;
        let holder = self.exact_member(self.policy.holder)?;
        if expected.previous == holder.leaf || &proof.data != expected {
            return Err(Error::Binding);
        }
        proof.verify(holder.device, HOLDER_ADMISSION, CAP)
    }
}
