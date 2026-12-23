//! Authenticate and remember a prospective replacement. This does not
//! prepare an MLS commit, enter a pending merge or grant a role.
use super::*;

const HOLDER_OFFER: &[u8] = b"vault room authenticated candidate offer/v1";
const HOLDER_OFFER_BYTES: usize = group::MAX_CONTROL + 24 * 1024;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ObservedCreatorOffer {
    pub selected: recovery::SessionBinding,
    pub candidate: recovery::SuccessorLeafProof,
    pub offer: recovery::CandidateOffer,
}

#[derive(Clone, Serialize)]
pub struct SaveObservedCreatorOffer {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub value: ObservedCreatorOffer,
}

impl ObservedCreatorOffer {
    pub fn checked(&self, policy: &recovery::VerifiedPolicy, holder: &SelectedHolderDirection) -> Result<recovery::CheckedIntent> {
        let body = &self.offer.intent.data;
        let package = group::digest(b"kg/room-recovery/key-package/v1", &self.offer.package);
        let (bound, _) = policy.creator_selection(body.request, &self.candidate, package).map_err(|_| Error::Conflict)?;
        holder.check(bound)?;
        if self.selected != bound || self.offer.direction.shares_material(&holder.key)
            || [holder.key.commitment().ok(), self.offer.direction.commitment().ok()] != body.next_routes.map(Some)
        {
            return Err(Error::Conflict);
        }
        policy.check_creator_successor(&self.offer.intent, &self.candidate, bound.parent, body.roster, package)
            .map_err(|_| Error::Conflict)
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_room_creator_offer(&mut self, room: Id) -> Result<Option<ObservedCreatorOffer>> {
        self.get(retained_key(room, HOLDER_OFFER)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), HOLDER_OFFER_BYTES))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_save_room_creator_offer(&mut self, save: &SaveObservedCreatorOffer) -> Result<bool> {
        let RecoveryScope::Room { room, leaf, revision } = save.scope else { return Err(Error::OwnerMismatch); };
        let settings = self.read_recovery_settings()?;
        if settings.generation != save.settings_generation || !settings.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room holder permission changed"));
        }
        let current = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let root = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        let subject = &root.policy.data;
        let choice = current.local.as_ref().is_some_and(|own| own.data.id == leaf && current.roster.contains(own));
        if !choice || subject.holder != leaf || subject.revision != revision
            || current.revision != save.expected_revision || save.value.selected.room != room
        {
            return Err(Error::Conflict);
        }
        let policy = root.validate(&current, roster_digest(&current)?)?;
        let direction = self.read_selected_holder_direction(room)?.ok_or(Error::OwnerMismatch)?;
        save.value.checked(&policy, &direction)?;
        if let Some(known) = self.read_room_creator_offer(room)? {
            if known == save.value { return Ok(false); }
            return Err(Error::PolicyRejected("previous room candidate needs reconciliation"));
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_room_creator_offer(&mut self, save: &SaveObservedCreatorOffer) -> Result<()> {
        if !self.check_save_room_creator_offer(save)? { return Ok(()); }
        let sealed = Zeroizing::new(runtime2::packed(&save.value, HOLDER_OFFER_BYTES)?);
        self.put(retained_key(save.value.selected.room, HOLDER_OFFER)?, &sealed, 0, true)
    }
}

impl RuntimeRepository {
    pub fn observed_room_creator_offer(&self, room: Id) -> Result<Option<ObservedCreatorOffer>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.read_room_creator_offer(room))
    }
}
