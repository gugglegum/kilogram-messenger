//! A final scoped anchor is carried by the exact completed decision.
use super::*;
use kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin;

impl LocalConversionStage {
    pub fn anchor_body(&self, before: &Record) -> Result<AdmissionOrigin> {
        self.check(before)?;
        if self.turn.prepared.len() != self.turn.plan.seats.len() { return Err(Error::Conflict); }
        let last = self.turn.prepared.last().ok_or(Error::OwnerMismatch)?;
        let original = before.local.as_ref().ok_or(Error::OwnerMismatch)?;
        if !before.roster.contains(original) { return Err(Error::OwnerMismatch); }
        let prior_creator = before.roster.iter().find(|row| row.data.peer == before.creator()).ok_or(Error::Conflict)?;
        let creator = self.turn.plan.seats.iter().find(|seat| seat.old == prior_creator.data.id)
            .ok_or(Error::Conflict)?.scoped.leaf().data.peer;
        let grants = last.after.iter().map(|leaf| {
            let replaced = self.turn.plan.seats.iter().find(|seat| seat.scoped.leaf() == leaf).ok_or(Error::Conflict)?;
            let grant = replaced.scoped.verify(before.kind()?, before.id(), creator).map_err(|_| Error::Conflict)?;
            let raw = grant.encode().map_err(|_| Error::Conflict)?;
            group::Limited::new(raw).map_err(|_| Error::Conflict)
        }).collect::<Result<Vec<_>>>()?;
        Ok(AdmissionOrigin {
            room: before.id(), genesis_digest: before.genesis_digest()?, kind: before.kind()?.into(),
            title: before.title().to_owned(), head: last.stage.data.child, creator, roster: last.after.clone(),
            grants: group::Limited::new(grants).map_err(|_| Error::Conflict)?,
        })
    }

    pub fn check_anchor(&self, before: &Record, anchor: &group::Signed<AdmissionOrigin>) -> Result<Id> {
        AdmissionOrigin::check_retained(anchor).map_err(|_| Error::Conflict)?;
        if self.anchor_body(before)? != anchor.data { return Err(Error::Conflict); }
        let bytes = encode(anchor)?;
        Ok(group::digest(b"kg/room/legacy-conversion/scoped-anchor/v1", &bytes))
    }
}
