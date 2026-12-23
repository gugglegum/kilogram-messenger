//! Draft bounded transfer for a selected ordinary member's Welcome. Framing
//! keeps the existing room control cap for each message.
use super::*;

impl LostMemberStagedWelcome {
    pub fn transfer_header(&self) -> LostMemberWelcomeHeader {
        LostMemberWelcomeHeader {
            checkpoint: self.checkpoint.clone(),
            issuer_stage: self.issuer_stage.clone(),
            after: self.after.clone(),
            readback: self.issuer_readback.clone(),
        }
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberWelcomeHeader {
    pub checkpoint: Signed<LostMemberCheckpoint>,
    pub issuer_stage: Signed<LostMemberStage>,
    pub after: wire::Roster,
    pub readback: crate::recovery_route_v1::ReadKey,
}

// Commits and Welcomes are encoded independently because both have the
// existing room control limit. This is not a general chunked transport.
pub type LostMemberWelcomePart = Limited<u8, { wire::MAX_CONTROL }>;

impl LostMemberWelcomeHeader {
    pub fn verify_selection(
        &self, policy: &VerifiedPolicy, creator: Option<&ConfirmedCreatorLeaf>, candidate: &LostMemberCandidate,
    ) -> Result<()> {
        let checked = policy.check_lost_member_candidate(&self.checkpoint, creator, candidate)?;
        checked.check_stage_shape(&self.issuer_stage.data, &self.after)?;
        self.issuer_stage.verify(self.checkpoint.data.issuer.device, MEMBER_STAGE, CAP)?;
        if self.readback.commitment()? != self.issuer_stage.data.readback {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn bind_parts(
        self, policy: &VerifiedPolicy, creator: Option<&ConfirmedCreatorLeaf>, candidate: LostMemberCandidate,
        commit: LostMemberWelcomePart, welcome: LostMemberWelcomePart,
    ) -> Result<LostMemberStagedWelcome> {
        self.verify_selection(policy, creator, &candidate)?;
        let stage = LostMemberStagedWelcome {
            checkpoint: self.checkpoint,
            candidate,
            issuer_stage: self.issuer_stage,
            after: self.after,
            issuer_readback: self.readback,
            commit,
            welcome,
        };
        stage.checked(policy, creator)?;
        Ok(stage)
    }
}
