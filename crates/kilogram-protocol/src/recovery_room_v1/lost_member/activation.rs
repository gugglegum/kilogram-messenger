//! A receipt from the new ordinary member retires one readback direction.
//! It never opens a room, creates a membership event or implies old Stored.
use super::*;

const ACTIVATED: &[u8] = b"room-recovery/1/lost-ordinary-member-activated";

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberActivated {
    pub room: Id,
    pub request: RequestId,
    pub stage: Id,
    pub child: Head,
    pub successor: Id,
    pub transition: Id,
}

impl LostMemberCommitProof {
    fn activation_receipt_body(&self, transition: &Signed<wire::Transition>) -> Result<LostMemberActivated> {
        let body = &transition.data;
        if body.group != self.checkpoint.data.room
            || body.head != self.issuer_stage.data.child || body.parent != self.issuer_stage.data.parent
            || body.roster != self.after || body.previous_roster != self.checkpoint.data.roster
            || !matches!(&body.change, wire::Change::RecoveredMember { proof } if &proof.member == self)
        {
            return Err(Error::Binding);
        }
        let selected = (&self.checkpoint.data, &self.candidate.intent.data, &self.issuer_stage.data);
        Ok(LostMemberActivated {
            room: body.group,
            request: self.candidate.intent.data.request,
            stage: wire::digest(b"room-recovery/1/display-lost-member-stage", &wire::encode(&selected, CAP)?),
            child: body.head,
            successor: self.candidate.intent.data.replacement.leaf,
            transition: wire::digest(b"commit-object", &wire::encode(transition, CAP)?),
        })
    }

    pub fn sign_activation_receipt(
        &self, transition: &Signed<wire::Transition>, signer: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<LostMemberActivated>> {
        if signer.device_id().as_bytes() != &self.candidate.intent.data.replacement.device {
            return Err(Error::Binding);
        }
        Signed::new(signer, ACTIVATED, self.activation_receipt_body(transition)?, CAP)
    }

    pub fn check_activation_receipt(
        &self, transition: &Signed<wire::Transition>, value: &Signed<LostMemberActivated>,
    ) -> Result<()> {
        if value.data != self.activation_receipt_body(transition)? { return Err(Error::Binding); }
        value.verify(self.candidate.intent.data.replacement.device, ACTIVATED, CAP)
    }
}
