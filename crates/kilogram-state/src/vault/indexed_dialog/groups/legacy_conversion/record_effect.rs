//! Construct the authorized local mode projection from the persisted turn.
use super::*;
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

impl LocalConversionStage {
    pub fn install_record(&self, before: &Record, next: &mut Record,
        receipts: &[group::Signed<conversion::Installed>], anchor: &group::Signed<AdmissionOrigin>) -> Result<Id> {
        self.check(before)?;
        let checked = self.turn.plan.check(before.opening()?, before.head, &before.roster)
            .map_err(|_| Error::Conflict)?;
        if self.turn.prepared.len() != self.turn.plan.seats.len() { return Err(Error::Conflict); }
        let first = self.turn.prepared.first().ok_or(Error::OwnerMismatch)?;
        let last = self.turn.prepared.last().ok_or(Error::OwnerMismatch)?;
        if next.origin != before.origin || next.head != last.stage.data.child || next.roster != last.after
            || next.local.as_ref().map(|leaf| leaf.data.id) != Some(self.local_leaf)
        {
            return Err(Error::Conflict);
        }
        let author = checked.check_durable_final(last.stage.data.child, &last.after, receipts)
            .map_err(|_| Error::Conflict)?;
        let decision = self.decision_for(before, receipts, anchor)?;
        let change = CreatorReplacement {
            parent: before.head, child: first.stage.data.child, before: before.creator(), after: author, decision,
        };
        next.finish_scoped_conversion(before, change, decision, anchor.clone())?;
        Ok(decision)
    }

    pub fn decision_for(&self, before: &Record, receipts: &[group::Signed<conversion::Installed>],
        anchor: &group::Signed<AdmissionOrigin>) -> Result<Id> {
        if self.turn.prepared.len() != self.turn.plan.seats.len() { return Err(Error::Conflict); }
        let first = self.turn.prepared.first().ok_or(Error::OwnerMismatch)?;
        let last = self.turn.prepared.last().ok_or(Error::OwnerMismatch)?;
        let channel_prefix = self.turn.prefix.as_ref().map(|prefix| {
            Ok::<_, Error>(group::digest(b"kg/room/legacy-conversion/old-prefix/v1", &encode(prefix)?))
        }).transpose()?;
        Ok(group::digest(b"kg/room/legacy-conversion/final/v1", &encode(&(
            first.stage.data.plan, first.stage.data.child, last.stage.data.child, receipts, channel_prefix, self.check_anchor(before, anchor)?,
        ))?))
    }
}
