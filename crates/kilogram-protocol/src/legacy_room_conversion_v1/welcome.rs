//! Verify the exact Commit for a continuing member without relaying the
//! sealed Welcome intended for the replaced seat.
use super::*;

impl Checked<'_> {
    pub fn check_continuing_stage(
        &self, index: usize, parent: Head, before: &Roster, after: &Roster,
        stage: &Signed<Stage>, commit: &[u8], approvals: &[Approval],
    ) -> Result<()> {
        self.check_approvals(approvals)?;
        let (expected, signer) = self.stage_body_with_digest(
            index, parent, stage.data.child, before, after, commit, stage.data.welcome,
        )?;
        if stage.data != expected { return Err(Error::Binding); }
        stage.verify(signer, SEAT_STAGE, group::MAX_CONTROL)
    }

    pub(super) fn stage_body_with_digest(
        &self, index: usize, parent: Head, child: Head, before: &Roster, after: &Roster,
        commit: &[u8], welcome: Id,
    ) -> Result<(Stage, Id)> {
        let step = self.seat_step(index, parent, before)?;
        if step.after != *after || parent.epoch.checked_add(1) != Some(child.epoch) || child.id == [0; 32]
            || !(1..=group::MAX_CONTROL).contains(&commit.len()) || welcome == [0; 32]
        {
            return Err(Error::Binding);
        }
        Ok((Stage {
            plan: self.digest, request: self.plan.request, index: u8::try_from(index).map_err(|_| Error::Binding)?,
            parent, child, committer: step.committer.data.id, removed: step.removed, added: step.added.data.id,
            before: digest(SEAT_STAGE, before)?, after: digest(SEAT_STAGE, after)?,
            commit: group::digest(SEAT_STAGE, commit), welcome,
        }, step.committer.data.peer.device))
    }
}
