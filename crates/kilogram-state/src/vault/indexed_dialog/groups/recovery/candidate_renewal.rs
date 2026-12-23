//! Protected observation and one local vote for an expired exact Room Stage.
//! The retained original Welcome and key package are used for every rehearsal.
use super::*;

const RENEWAL: &[u8] = b"vault room exact candidate renewal/v1";
const MAX_RENEWAL: usize = 6 * 1024;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CandidateRenewal {
    pub holder: group::Signed<recovery::RoomStageChoice>,
    pub own: Option<group::Signed<recovery::RoomStageChoice>>,
}

#[derive(Clone, Serialize)]
pub enum CandidateRenewalAction {
    Observe(group::Signed<recovery::RoomStageChoice>),
    Approve {
        displayed: Id,
        own: group::Signed<recovery::RoomStageChoice>,
        confirmation: Box<SaveCandidateConfirmation>,
    },
}

#[derive(Clone, Serialize)]
pub struct SaveCandidateRenewal {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub action: CandidateRenewalAction,
}

impl CandidateRenewal {
    pub fn display(&self) -> Result<Id> {
        Ok(group::digest(b"kg/room-recovery/display-renewal/v1", &encode(&self.holder)?))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn candidate_renewal(&mut self, room: Id) -> Result<Option<CandidateRenewal>> {
        self.get(retained_key(room, RENEWAL)?)?
            .map(|raw| runtime2::unpack(&raw, MAX_RENEWAL)).transpose()
    }

    fn check_candidate_renewal(&mut self, update: &SaveCandidateRenewal) -> Result<Option<(Id, CandidateRenewal)>> {
        let (room, proposal, policy) = self.candidate_work(update.scope, update.settings_generation, update.wall)?;
        let observed = self.observed_room_candidate_stage(room)?.ok_or(Error::OwnerMismatch)?;
        let key_package = group::digest(b"kg/room-recovery/key-package/v1", &proposal.keys.package);
        let checked = observed.checked(&policy, &proposal.selected.intent, &proposal.keys.leaf, key_package)
            .map_err(|_| Error::Conflict)?;
        let before = self.candidate_renewal(room)?;
        let next = match &update.action {
            CandidateRenewalAction::Observe(holder) => {
                checked.check_room_stage_choice(&observed.holder_stage, holder).map_err(|_| Error::Conflict)?;
                if holder.data.side != recovery::Side::Holder || !(holder.data.issued..holder.data.expires).contains(&update.wall) {
                    return Err(Error::PolicyRejected("room holder renewal window changed"));
                }
                if let Some(known) = before {
                    if known.holder == *holder { return Ok(None); }
                    if known.holder.data.revision >= holder.data.revision || known.holder.data.stage != holder.data.stage {
                        return Err(Error::Conflict);
                    }
                }
                CandidateRenewal { holder: holder.clone(), own: None }
            }
            CandidateRenewalAction::Approve { displayed, own, confirmation } => {
                let mut retained = before.ok_or(Error::OwnerMismatch)?;
                if retained.display()? != *displayed || own.data.issued != update.wall
                    || own.data.revision != retained.holder.data.revision
                    || confirmation.scope != update.scope || confirmation.settings_generation != update.settings_generation
                    || confirmation.wall != update.wall
                {
                    return Err(Error::Conflict);
                }
                checked.room_stage_consent(&observed.holder_stage, [&retained.holder, own], update.wall)
                    .map_err(|_| Error::PolicyRejected("exact room renewal interval changed"))?;
                self.check_save_candidate_confirmation(confirmation)?;
                if let Some(known) = &retained.own {
                    if known == own { return Ok(None); }
                    return Err(Error::Conflict);
                }
                retained.own = Some(own.clone());
                retained
            }
        };
        Ok(Some((room, next)))
    }

    pub(in crate::vault::indexed_dialog) fn check_save_candidate_renewal(&mut self, update: &SaveCandidateRenewal) -> Result<()> {
        self.check_candidate_renewal(update).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn save_candidate_renewal(&mut self, update: &SaveCandidateRenewal) -> Result<()> {
        let Some((room, next)) = self.check_candidate_renewal(update)? else { return Ok(()); };
        if let CandidateRenewalAction::Approve { confirmation, .. } = &update.action {
            self.apply_save_candidate_confirmation(confirmation)?;
        }
        let raw = runtime2::packed(&next, MAX_RENEWAL)?;
        self.put(retained_key(room, RENEWAL)?, &raw, 0, true)
    }

    pub(super) fn remove_candidate_renewal(&mut self, room: Id) -> Result<()> {
        if self.candidate_renewal(room)?.is_some() { self.remove(retained_key(room, RENEWAL)?)?; }
        Ok(())
    }
}

impl RuntimeRepository {
    pub fn room_candidate_renewal(&self, room: Id) -> Result<Option<CandidateRenewal>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.candidate_renewal(room))
    }
}
