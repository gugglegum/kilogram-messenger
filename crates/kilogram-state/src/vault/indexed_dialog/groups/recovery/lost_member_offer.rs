//! Draft protected public offer at the current issuer. A live authenticated
//! stream may register a request, but cannot select the user decision.
use super::*;

const OBSERVED_OFFER: &[u8] = b"vault room lost ordinary member offer/v1";
const OBSERVED_OFFER_CAP: usize = 2 * group::MAX_CONTROL;
const CHOICE_LIFETIME: u64 = 10 * 60;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ObservedLostMemberOffer {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub admitted: u64,
    pub checkpoint: group::Signed<recovery::LostMemberCheckpoint>,
    pub candidate: recovery::LostMemberCandidate,
}

impl ObservedLostMemberOffer {
    pub fn display(&self) -> Result<Id> {
        let statement = (&self.scope, self.settings_generation, self.admitted,
            &self.checkpoint.data, &self.candidate.intent.data);
        Ok(group::digest(b"kg/room-recovery/display-observed-member/v1", &encode(&statement)?))
    }

    pub(super) fn current(&self, wall: u64) -> bool {
        (self.admitted..self.admitted.saturating_add(CHOICE_LIFETIME)).contains(&wall)
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn observed_lost_member(&mut self, room: Id) -> Result<Option<ObservedLostMemberOffer>> {
        self.get(retained_key(room, OBSERVED_OFFER)?)?
            .map(|raw| runtime2::unpack(&raw, OBSERVED_OFFER_CAP))
            .transpose()
    }

    fn current_lost_member_offer(
        &mut self, offer: &ObservedLostMemberOffer, wall: u64,
    ) -> Result<Id> {
        let RecoveryScope::Room { room, leaf, revision } = offer.scope else { return Err(Error::OwnerMismatch); };
        let settings = self.read_recovery_settings()?;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || settings.generation != offer.settings_generation || !settings.allows(offer.scope)
            || wall < self.account_profile()?.wall_high_water || !offer.current(wall)
        {
            return Err(Error::PolicyRejected("room restoration offer no longer current"));
        }
        let current = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        if current.phase != Phase::Active || current.conflict.is_some() || current.closure.is_some()
            || current.pending.is_some()
            || current.local.as_ref().is_none_or(|own| {
                own.data.id != leaf || own.data.peer != current.creator() || !current.roster.contains(own)
            })
        {
            return Err(Error::Conflict);
        }
        let proof = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        if proof.policy.data.creator != leaf || proof.policy.data.revision != revision
            || offer.checkpoint.data.head != current.head || offer.checkpoint.data.roster != current.roster
            || offer.checkpoint.data.issuer.leaf != leaf
        {
            return Err(Error::Conflict);
        }
        let policy = proof.validate(&current, roster_digest(&current)?)?;
        policy.check_lost_member_candidate(&offer.checkpoint, None, &offer.candidate)
            .map_err(|_| Error::PolicyRejected("room member authority changed"))?;
        Ok(room)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_lost_member_offer(
        &mut self, offer: &ObservedLostMemberOffer,
    ) -> Result<Option<(Id, Vec<u8>)>> {
        let room = self.current_lost_member_offer(offer, offer.admitted)?;
        if let Some(known) = self.observed_lost_member(room)? {
            let same = known.scope == offer.scope && known.checkpoint == offer.checkpoint && known.candidate == offer.candidate;
            if same && known.settings_generation == offer.settings_generation && known.current(offer.admitted) {
                return Ok(None);
            }
            if !same || offer.admitted <= known.admitted {
                // A different claimant cannot displace the retained offer
                // just by waiting. A new stage always needs a new gesture.
                return Err(Error::Conflict);
            }
        }
        if self.lost_member_issuer_stage(room)?.is_some() {
            return Err(Error::Conflict);
        }
        let bytes = runtime2::packed(offer, OBSERVED_OFFER_CAP)?;
        Ok(Some((room, bytes)))
    }

    pub(in crate::vault::indexed_dialog) fn save_lost_member_offer(
        &mut self, offer: &ObservedLostMemberOffer,
    ) -> Result<()> {
        let Some((room, raw)) = self.check_save_lost_member_offer(offer)? else { return Ok(()); };
        self.put(retained_key(room, OBSERVED_OFFER)?, &raw, (OBSERVED_OFFER_CAP - raw.len()) as u64, true)
    }

    pub(super) fn check_lost_member_issuer_action(
        &mut self, scope: RecoveryScope, display: Id, wall: u64,
    ) -> Result<ObservedLostMemberOffer> {
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        let observed = self.observed_lost_member(room)?.ok_or(Error::OwnerMismatch)?;
        if scope != observed.scope || display != observed.display()? {
            return Err(Error::Conflict);
        }
        self.current_lost_member_offer(&observed, wall)?;
        Ok(observed)
    }
}

impl RuntimeRepository {
    pub fn room_lost_member_offer(&self, scope: RecoveryScope, wall: u64) -> Result<Option<ObservedLostMemberOffer>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        let RecoveryScope::Room { room, .. } = scope else { return Ok(None); };
        self.read_groups(|work| {
            let Some(known) = work.observed_lost_member(room)? else { return Ok(None); };
            if known.scope != scope || !known.current(wall) { return Ok(None); }
            work.current_lost_member_offer(&known, wall)?;
            Ok(Some(known))
        })
    }

    pub fn checked_lost_member_issuer_offer(&self, scope: RecoveryScope, id: Id, wall: u64)
        -> Result<Option<ObservedLostMemberOffer>>
    {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| work.check_lost_member_issuer_action(scope, id, wall).map(Some))
    }
}

impl<'a, N, V> Work<'a, N, V>
where N: ReadableTable<&'static [u8], &'static [u8]>,
      V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn remove_lost_member_observation(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, OBSERVED_OFFER)?)
    }
}
