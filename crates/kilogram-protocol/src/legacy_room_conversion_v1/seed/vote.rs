//! Bind each selected plan and its approval to the existing signed request.
use super::*;

impl CurrentRequest<'_> {
    pub fn verify_plan(&self, plan: &Plan) -> Result<()> {
        let current = &self.signed.data;
        if plan.room != current.room || plan.old_head != current.head
            || plan.old_roster != current.roster || plan.genesis != current.genesis
            || plan.request != current.request || plan.holder != current.holder
            || plan.seats.len() != current.seats.len()
        {
            return Err(Error::Binding);
        }
        for (offered, chosen) in current.seats.iter().zip(plan.seats.iter()) {
            if offered.old != chosen.old || chosen.scoped.leaf().data.id != offered.incarnation
                || chosen.old == self.creator && chosen.scoped != current.publisher
            {
                return Err(Error::Binding);
            }
        }
        Ok(())
    }
}

impl Checked<'_> {
    pub fn verify_approval(&self, previous: Id, approval: &Approval) -> Result<()> {
        let selected = self.consent(previous)?;
        if approval.old.data != selected || approval.scoped.data != selected {
            return Err(Error::Binding);
        }
        approval.old.verify(exact(self.start, previous)?.data.peer.device, OLD_CONSENT, group::MAX_CONTROL)?;
        approval.scoped.verify(self.seat(previous)?.scoped.leaf().data.peer.device, NEW_CONSENT, group::MAX_CONTROL)
    }
}
