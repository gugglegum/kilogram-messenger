//! Proof of an exact pair of durable final choices. Authorizes staging only.
use super::*;

const FINAL_AWARE: &[u8] = b"direct-recovery/1/final-choices-retained";
const FINAL_CONSENTS: &[u8] = b"direct-recovery/1/final-consents";

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct FinalChoicesRetained {
    pub subject: Subject,
    pub decisions: Id,
}

impl CheckedIntent {
    fn final_consents(
        &self,
        selection: &Signed<Subject>,
        choices: [&Signed<Consent>; 2],
        wall: u64,
    ) -> Result<Id> {
        self.verify_selection(selection)?;
        for role in [Role::Coordinator, Role::Partner] {
            self.verify_consent(choices[role.index()], role, wall, 1)?;
        }
        Ok(wire::digest(
            FINAL_CONSENTS,
            &wire::encode(&(selection, choices), CONTROL_CAP)?,
        ))
    }

    /// Call after the exact local and remote choices have been retained.
    pub fn choices_retained(
        &self,
        role: Role,
        signer: &DeviceIdentity,
        selection: &Signed<Subject>,
        choices: [&Signed<Consent>; 2],
        wall: u64,
    ) -> Result<Signed<FinalChoicesRetained>> {
        self.verify_signer(role, signer)?;
        Signed::new(signer, FINAL_AWARE, FinalChoicesRetained {
            subject: self.subject(role),
            decisions: self.final_consents(selection, choices, wall)?,
        }, CONTROL_CAP)
    }

    pub fn check_retained_choices(
        &self,
        role: Role,
        proof: &Signed<FinalChoicesRetained>,
        selection: &Signed<Subject>,
        choices: [&Signed<Consent>; 2],
        wall: u64,
    ) -> Result<()> {
        if proof.data.subject != self.subject(role)
            || proof.data.decisions != self.final_consents(selection, choices, wall)?
        {
            return Err(Error::Binding);
        }
        proof.verify(self.devices[role.index()], FINAL_AWARE, CONTROL_CAP)
    }
}
