//! Stable observed proposal for the exact prepared card. The authenticated
//! session that produced it can change; the displayed local choice cannot.
use super::*;
use kilogram_identity::{MAX_SCOPED_GRANT_BYTES, ScopedGrant};
use kilogram_protocol::{
    groups_v1::{self as wire, Limited, RequestId},
    recovery_direct_v1::{Predecessor, Role},
};

const CAP: usize = 6 * 1024;
const PROPOSE_DOMAIN: &[u8] = b"direct-recovery/1/candidate-for-local-review";

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PeerCandidate {
    pub request: RequestId,
    pub prior: Predecessor,
    pub role: Role,
    pub successor: Limited<u8, MAX_SCOPED_GRANT_BYTES>,
}

impl PeerCandidate {
    pub(super) fn check(&self, retained: &PreparedDirect) -> Result<()> {
        if self.request == [0; 16]
            || &self.prior != &retained.anchor().initial
            || self.role == retained.role()
        {
            return Err(Error::Conflict);
        }
        let next = ScopedGrant::decode(&self.successor)
            .map_err(|_| Error::PolicyRejected("Direct recovery candidate grant"))?;
        let pinned = self.prior.floors[self.role.index()];
        next.check_floor(pinned).map_err(|_| Error::Conflict)?;
        next.active_credential().map_err(|_| Error::Conflict)?;
        Ok(())
    }

    pub fn display_digest(&self) -> Result<Id> {
        let raw = runtime2::packed(self, CAP)?;
        Ok(wire::digest(PROPOSE_DOMAIN, &raw))
    }
}

#[derive(Clone, Serialize)]
pub struct StorePeerCandidate {
    pub scope: Scope,
    pub candidate: PeerCandidate,
    pub settings_generation: u64,
    pub wall: u64,
}

pub(super) fn key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery observed proposal/v1", &[slot]),
    )
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(in crate::vault::indexed_dialog) fn check_peer_candidate(
        &mut self,
        update: &StorePeerCandidate,
    ) -> Result<bool> {
        let Scope::Direct {
            slot,
            pair,
            generation,
        } = update.scope
        else {
            return Err(Error::OwnerMismatch);
        };
        let settings = self.read_recovery_settings()?;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || !settings.allows(update.scope)
            || settings.generation != update.settings_generation
            || update.wall < self.account_profile()?.wall_high_water
            || self.read_cutover(slot)?.is_some() || self.observe_provisional_refusal(slot)?.is_some()
        {
            return Err(Error::PolicyRejected(
                "Direct recovery proposal no longer current",
            ));
        }
        let retained = self
            .exact_direct_preparation(slot, pair, generation)?
            .ok_or(Error::OwnerMismatch)?;
        update.candidate.check(&retained)?;
        match self.read_peer_candidate(slot)? {
            Some(prior) if prior == update.candidate => Ok(false),
            Some(_) => Err(Error::Conflict),
            None => Ok(true),
        }
    }

    pub(super) fn read_peer_candidate(&mut self, slot: u8) -> Result<Option<PeerCandidate>> {
        self.get(key(slot)?)?
            .map(|raw| runtime2::unpack(&raw, CAP))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn store_peer_candidate(
        &mut self,
        update: &StorePeerCandidate,
    ) -> Result<()> {
        if !self.check_peer_candidate(update)? {
            return Ok(());
        }
        let Scope::Direct { slot, .. } = update.scope else {
            return Err(Error::OwnerMismatch);
        };
        let raw = runtime2::packed(&update.candidate, CAP)?;
        self.put(key(slot)?, &raw, (CAP - raw.len()) as u64, true)
    }
}
