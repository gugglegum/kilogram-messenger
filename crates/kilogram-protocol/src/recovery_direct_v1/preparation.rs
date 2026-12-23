//! Recovery preparation carried only between already admitted endpoints.
//! Nothing in this exchange authorizes later recovery admission.
use super::*;
use crate::{groups_v1::Limited, recovery_route_v1::ReadKey};
use kilogram_identity::{MAX_SCOPED_GRANT_BYTES, ScopedGrant};
use zeroize::Zeroizing;

const OFFER: &[u8] = b"direct-recovery/1/prepare-current-carrier";
const HOLDER: &[u8] = b"direct-recovery/1/prepare-current-holder";

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct PreparationTerms {
    pub request: RequestId,
    pub pair: Id,
    pub scope: ScopedIdentityScope,
    pub generation: u64,
    pub checkpoint: Id,
    pub lanes: [Id; 2],
    pub epochs: [Id; 2],
}

/// This object only appears on a connection already authenticated through
/// the old ordinary Direct path. Neither it nor its signatures are part
/// of the material later presented to a recovered profile's peer.
#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct CarrierPreparation {
    pub selected_lanes: [Id; 2],
    pub selected_epochs: [Id; 2],
    pub terms: PreparationTerms,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct PrepareHello {
    pub carrier: CarrierPreparation,
    pub challenge: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PreparationGrant {
    pub grant: Limited<u8, MAX_SCOPED_GRANT_BYTES>,
    pub read: ReadKey,
}

/// Each poll repeats at most these three bounded values. A vote or Ready
/// carries its own durable subject; transport freshness does not enter it.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PreparationReport {
    pub grant: PreparationGrant,
    pub approval: Option<Signed<Anchor>>,
    pub ready: Option<Signed<AnchorReady>>,
    pub complete: bool,
    pub observed_peer_complete: bool,
}

impl CarrierPreparation {
    pub fn check(&self) -> Result<()> {
        let t = self.terms;
        if t.request == [0; 16]
            || [t.pair, t.checkpoint, t.scope.id, t.scope.incarnation].contains(&[0; 32])
            || t.scope.purpose != ScopedPurpose::Direct
            || !distinct(t.lanes)
            || !distinct(t.epochs)
            || !distinct(self.selected_lanes)
            || !distinct(self.selected_epochs)
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn subject(&self, role: Role) -> Result<Subject> {
        Ok(Subject {
            request: self.terms.request,
            intent: wire::digest(OFFER, &wire::encode(self, CONTROL_CAP)?),
            generation: self.terms.generation,
            role,
        })
    }

    fn check_session(&self, session: &Session) -> Result<()> {
        if session.subject != self.subject(session.subject.role)?
            || session.action != Action::Prepare
            || session.exporter == [0; 32]
            || !distinct(session.challenges)
            || !distinct(session.endpoints)
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn sign_holder(
        &self,
        session: Session,
        signer: &DeviceIdentity,
    ) -> Result<Signed<Session>> {
        self.check_session(&session)?;
        Signed::new(signer, HOLDER, session, CONTROL_CAP)
    }

    pub fn verify_holder(
        &self,
        expected: &Session,
        proven: &Signed<Session>,
        retained_device: Id,
    ) -> Result<()> {
        self.check_session(expected)?;
        if &proven.data != expected {
            return Err(Error::Binding);
        }
        proven.verify(retained_device, HOLDER, CONTROL_CAP)
    }

    pub fn anchor(&self, material: [&PreparationGrant; 2]) -> Result<Anchor> {
        if material[0].read.shares_material(&material[1].read) {
            return Err(Error::Binding);
        }
        let grants = material.map(|value| {
            let grant = ScopedGrant::decode(&value.grant).map_err(|_| Error::Binding)?;
            if grant.floor().scope != self.terms.scope {
                return Err(Error::Binding);
            }
            grant.active_credential().map_err(|_| Error::Binding)?;
            Ok(grant.floor())
        });
        let [a, b] = grants;
        let terms = self.terms;
        let anchor = Anchor {
            request: terms.request,
            initial: Predecessor {
                pair: terms.pair,
                scope: terms.scope,
                generation: terms.generation,
                checkpoint: terms.checkpoint,
                lanes: terms.lanes,
                epochs: terms.epochs,
                floors: [a?, b?],
            },
            routes: [
                material[0].read.commitment()?,
                material[1].read.commitment()?,
            ],
        };
        anchor.initial.validate()?;
        Ok(anchor)
    }
}

impl PreparationGrant {
    pub fn verify_publisher(&self, seed: &Zeroizing<Id>) -> Result<()> {
        if **seed == [0; 32]
            || self.read.record_key()
                != DeviceIdentity::from_secret_bytes(**seed)
                    .device_id()
                    .as_bytes()
        {
            return Err(Error::Binding);
        }
        Ok(())
    }
}
