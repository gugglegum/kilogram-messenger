//! One protected next-device candidate before ordinary native lanes exist.
//! The durable proposal remains local until fresh scoped peer proof.
use super::*;
use crate::vault::indexed_dialog::ScopedPairKeys;
use kilogram_identity::{DeviceIdentity, MAX_SCOPED_GRANT_BYTES, ScopedGrant, VerifiedScopedGrant};
use kilogram_protocol::{
    groups_v1::{self as wire, Limited, RequestId},
    recovery_direct_v1::{Predecessor, ProposeHello, Role},
    recovery_route_v1::ReadKey,
};
use zeroize::Zeroize;

const CAP: usize = 6 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct LocalProposal {
    scope: Scope,
    action: Id,
    request: RequestId,
    role: Role,
    prior: Predecessor,
    next: Limited<u8, MAX_SCOPED_GRANT_BYTES>,
    keys: ScopedPairKeys,
    route: ReadKey,
    publisher: Id,
}

impl Drop for LocalProposal {
    fn drop(&mut self) {
        self.publisher.zeroize();
    }
}

impl LocalProposal {
    pub fn new(
        scope: Scope,
        action: Id,
        request: RequestId,
        preparation: &PreparedDirect,
        grant: VerifiedScopedGrant,
        keys: ScopedPairKeys,
        route: ReadKey,
        publisher: Zeroizing<Id>,
    ) -> Result<Self> {
        let prior = preparation.anchor().initial.clone();
        let local = Self {
            scope,
            action,
            request,
            role: preparation.role(),
            prior,
            next: Limited::new(grant.encode().map_err(|_| invalid())?).map_err(|_| invalid())?,
            keys,
            route,
            publisher: *publisher,
        };
        local.check(preparation)?;
        Ok(local)
    }

    pub(super) fn check(&self, preparation: &PreparedDirect) -> Result<()> {
        let Scope::Direct {
            slot,
            pair,
            generation,
        } = self.scope
        else {
            return Err(Error::OwnerMismatch);
        };
        let prior = &preparation.anchor().initial;
        if self.action == [0; 32]
            || self.request == [0; 16]
            || preparation.slot() != slot
            || prior.pair != pair
            || prior.generation != generation
            || self.role != preparation.role()
            || self.prior != *prior
            || self.publisher == [0; 32]
            || self.route.record_key()
                != DeviceIdentity::from_secret_bytes(self.publisher)
                    .device_id()
                    .as_bytes()
            || preparation
                .routes()
                .iter()
                .any(|old| self.route.shares_material(old))
        {
            return Err(Error::Conflict);
        }
        let grant = self.grant()?;
        let floor = prior.floors[self.role.index()];
        grant.check_floor(floor).map_err(|_| invalid())?;
        let (certificate, _) = grant.active_credential().map_err(|_| invalid())?;
        if grant.floor().revision <= floor.revision
            || certificate.device_id() != self.keys.signing().device_id()
            || certificate.encryption_public_key() != self.keys.encryption().public_key()
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn stamp(&self) -> Result<Id> {
        let bytes = Zeroizing::new(runtime2::packed(self, CAP)?);
        Ok(wire::digest(b"direct-recovery/local-proposal/v1", &bytes))
    }

    pub fn grant(&self) -> Result<VerifiedScopedGrant> {
        ScopedGrant::decode(&self.next).map_err(|_| invalid())
    }

    pub fn keys(&self) -> ScopedPairKeys {
        self.keys.clone()
    }

    pub fn next_publication(&self) -> (ReadKey, Zeroizing<Id>) {
        (self.route.clone(), Zeroizing::new(self.publisher))
    }

    pub fn request(&self) -> RequestId {
        self.request
    }

    pub fn hello(&self, challenge: Id) -> Result<ProposeHello> {
        let value = ProposeHello {
            pair: self.prior.pair,
            request: self.request,
            generation: self
                .prior
                .generation
                .checked_add(1)
                .ok_or(Error::Bound("recovery generation"))?,
            role: self.role,
            challenge,
        };
        value
            .subject(&self.prior, self.role)
            .map_err(|_| invalid())?;
        Ok(value)
    }
}

#[derive(Clone, Serialize)]
pub struct StoreLocalProposal {
    pub proposal: LocalProposal,
    pub wall: u64,
}

pub(super) fn key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery local proposal/v1", &[slot]),
    )
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_local_proposal(&mut self, slot: u8) -> Result<Option<LocalProposal>> {
        self.get(key(slot)?)?
            .map(|raw| runtime2::unpack(&raw, CAP))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_save_local_proposal(
        &mut self,
        store: &StoreLocalProposal,
    ) -> Result<bool> {
        if self.root.layout != RootLayout::RuntimeRecovery20
            || !self.read_recovery_settings()?.allows(store.proposal.scope)
            || store.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected(
                "Direct recovery proposal no longer current",
            ));
        }
        let Scope::Direct {
            slot,
            pair,
            generation,
        } = store.proposal.scope
        else {
            return Err(Error::OwnerMismatch);
        };
        let retained = self
            .exact_direct_preparation(slot, pair, generation)?
            .ok_or(Error::OwnerMismatch)?;
        store.proposal.check(&retained)?;
        if let Some(already) = self.read_local_proposal(slot)? {
            if already.stamp()? == store.proposal.stamp()? {
                return Ok(false);
            }
            return Err(Error::Conflict);
        }
        if self.read_cutover(slot)?.is_some() || self.observe_provisional_refusal(slot)?.is_some() {
            return Err(Error::Conflict);
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_local_proposal(
        &mut self,
        store: &StoreLocalProposal,
    ) -> Result<()> {
        if !self.check_save_local_proposal(store)? {
            return Ok(());
        }
        let Scope::Direct { slot, .. } = store.proposal.scope else {
            return Err(Error::OwnerMismatch);
        };
        let raw = Zeroizing::new(runtime2::packed(&store.proposal, CAP)?);
        self.put(key(slot)?, &raw, (CAP - raw.len()) as u64, true)
    }
}

fn invalid() -> Error {
    Error::PolicyRejected("invalid Direct recovery proposal authority")
}
