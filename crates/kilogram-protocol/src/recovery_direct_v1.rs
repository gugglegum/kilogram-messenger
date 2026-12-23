//! Direct recovery proof subjects. The Owner supplies the retained predecessor,
//! current authority floors, route generation, and its own durable phase.
use crate::groups_v1::{self as wire, Error, Id, RequestId, Result, Signed};
use kilogram_identity::{
    DeviceIdentity, ScopedAuthorityFloor, ScopedIdentityScope, ScopedPurpose, VerifiedScopedGrant,
};
use serde::{Deserialize, Serialize};

#[cfg(test)]
mod tests;

mod readout;
mod final_intent;
mod final_aware;
pub use final_aware::FinalChoicesRetained;
mod preparation;
mod proposal;
mod bind;
pub use bind::BindLocator;
mod review;
mod rehearsal_opening;
pub use rehearsal_opening::{NativeOpening, Opened, RehearsalChallenge, RehearsalHello, RehearsalStatus};
pub use review::{RehearsalVote, Review};
pub use preparation::{CarrierPreparation, PrepareHello, PreparationGrant, PreparationReport, PreparationTerms};
pub use readout::{ReadOutcomeChallenge, ReadOutcomeHello, ReadOutcomeReply};
pub use proposal::{ProposalHolder, ProposeHello};
pub use final_intent::ArchiveVote;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum ControlHello {
    ReadOutcome(ReadOutcomeHello),
    Prepare(PrepareHello),
    Propose(ProposeHello),
    Rehearse(RehearsalHello),
    BindOrdinaryRoute(ReadOutcomeHello),
    ReconcileOutcome(ReadOutcomeHello),
    EstablishRoomRoute(crate::recovery_room_v1::EstablishRouteHello),
    CoordinateRoomPolicy(crate::recovery_room_v1::RoomCoordinationHello),
    OfferRoomCreator(crate::recovery_room_v1::CandidateHello),
    ReadRoomCreator(crate::recovery_room_v1::CreatorReadHello),
    ReadRoomReader(crate::recovery_room_v1::ReaderHello),
    CoordinateRoomCut(crate::recovery_room_v1::CutHello),
    ConfirmRoomCreatorRenewal(crate::recovery_room_v1::CreatorReadHello),
    CoordinateRoomResume(crate::recovery_room_v1::ResumeHello),
    ProbeLostRoomIssuer(crate::recovery_room_v1::LostMemberProbe),
    ProbeLostRoomHolder(crate::recovery_room_v1::LostMemberProbe),
    AskLostRoomIssuerAddress(crate::recovery_room_v1::RoomIssuerLookup),
    ReadReturnedRoomMember(crate::recovery_room_v1::LostMemberReadbackHello),
}

pub const ALPN: &[u8] = b"kilogram-recovery/1";
pub const CONTROL_CAP: usize = 8 * 1024;
const CONSENT_WINDOW: u64 = 10 * 60;
const INTENT: &[u8] = b"direct-recovery/1/intent";
const ANCHOR: &[u8] = b"direct-recovery/1/anchor";
const ANCHOR_READY: &[u8] = b"direct-recovery/1/anchor-ready";
const CHOICE: &[u8] = b"direct-recovery/1/choice";
pub const CONSENT: &[u8] = b"direct-recovery/1/consent";
pub const SESSION: &[u8] = b"direct-recovery/1/session";
pub const PREPARED: &[u8] = b"direct-recovery/1/prepared";
pub const COMMITTED: &[u8] = b"direct-recovery/1/committed";
const PREPARATIONS: &[u8] = b"direct-recovery/1/preparations";
const ABORT: &[u8] = b"direct-recovery/1/abort";

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum Role {
    Coordinator,
    Partner,
}

impl Role {
    pub const fn index(self) -> usize {
        match self {
            Self::Coordinator => 0,
            Self::Partner => 1,
        }
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Predecessor {
    pub pair: Id,
    pub scope: ScopedIdentityScope,
    pub generation: u64,
    pub checkpoint: Id,
    pub lanes: [Id; 2],
    pub epochs: [Id; 2],
    pub floors: [ScopedAuthorityFloor; 2],
}

/// Created on the already admitted ordinary connection. The old, local
/// mapping to a legacy card is intentionally absent from the wire anchor.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    pub request: RequestId,
    pub initial: Predecessor,
    pub routes: [Id; 2],
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct AnchorReady {
    pub request: RequestId,
    pub digest: Id,
    pub role: Role,
}

impl Anchor {
    pub fn sign(&self, signing: &DeviceIdentity) -> Result<Signed<Self>> {
        Signed::new(signing, ANCHOR, self.clone(), CONTROL_CAP)
    }

    pub fn verify(
        &self,
        signed: [&Signed<Self>; 2],
        grants: [&VerifiedScopedGrant; 2],
    ) -> Result<Id> {
        self.initial.validate()?;
        if self.request == [0; 16] || !distinct(self.routes) {
            return Err(Error::Binding);
        }
        let devices = signing_devices(&self.initial, &self.initial.floors, grants)?;
        for (proof, signer) in signed.into_iter().zip(devices) {
            if proof.data != *self {
                return Err(Error::Binding);
            }
            proof.verify(signer, ANCHOR, CONTROL_CAP)?;
        }
        Ok(wire::digest(ANCHOR, &wire::encode(self, CONTROL_CAP)?))
    }

    pub fn verify_approval(
        &self,
        proof: &Signed<Self>,
        role: Role,
        grant: &VerifiedScopedGrant,
    ) -> Result<()> {
        self.initial.validate()?;
        if self.request == [0; 16] || !distinct(self.routes)
            || proof.data != *self || grant.floor() != self.initial.floors[role.index()]
        {
            return Err(Error::Binding);
        }
        let credential = grant.active_credential().map_err(|_| Error::Binding)?.0;
        proof.verify(*credential.device_id().as_bytes(), ANCHOR, CONTROL_CAP)
    }

    pub fn ready(
        &self,
        signing: &DeviceIdentity,
        role: Role,
        digest: Id,
    ) -> Result<Signed<AnchorReady>> {
        Signed::new(
            signing,
            ANCHOR_READY,
            AnchorReady {
                request: self.request,
                digest,
                role,
            },
            CONTROL_CAP,
        )
    }

    pub fn verify_ready(
        &self,
        ready: &Signed<AnchorReady>,
        role: Role,
        digest: Id,
        grant: &VerifiedScopedGrant,
    ) -> Result<()> {
        if ready.data
            != (AnchorReady {
                request: self.request,
                digest,
                role,
            })
            || grant.floor() != self.initial.floors[role.index()]
        {
            return Err(Error::Binding);
        }
        let credential = grant.active_credential().map_err(|_| Error::Binding)?.0;
        ready.verify(
            *credential.device_id().as_bytes(),
            ANCHOR_READY,
            CONTROL_CAP,
        )
    }
}

impl Predecessor {
    fn validate(&self) -> Result<()> {
        if self.scope.purpose != ScopedPurpose::Direct
            || [
                self.pair,
                self.scope.id,
                self.scope.incarnation,
                self.checkpoint,
            ]
            .contains(&[0; 32])
            || !distinct(self.lanes)
            || !distinct(self.epochs)
            || self.floors[0].authority == self.floors[1].authority
            || self
                .floors
                .iter()
                .any(|floor| floor.scope != self.scope || floor.revision < 1)
        {
            return Err(Error::Binding);
        }
        Ok(())
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Intent {
    pub request: RequestId,
    pub prior: Predecessor,
    pub next_generation: u64,
    pub next_floors: [ScopedAuthorityFloor; 2],
    pub next_epochs: [Id; 2],
    pub history_boundary: Id,
    pub next_routes: [Id; 2],
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct Subject {
    pub request: RequestId,
    pub intent: Id,
    pub generation: u64,
    pub role: Role,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Consent {
    pub subject: Subject,
    pub decision: u64,
    pub not_before: u64,
    pub expires: u64,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum Action {
    Propose,
    ReadOutcome,
    Continue,
    Prepare,
    ReconcileOutcome,
    BindOrdinaryRoute,
}

impl Action {
    pub fn carries_outcome(self) -> bool {
        matches!(self, Self::ReadOutcome | Self::ReconcileOutcome)
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub subject: Subject,
    pub action: Action,
    pub endpoints: [Id; 2],
    pub challenges: [Id; 2],
    pub exporter: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Prepared {
    pub subject: Subject,
    pub stage: Id,
    pub routes: [Id; 2],
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Committed {
    pub subject: Subject,
    pub preparations: Id,
    pub epochs: [Id; 2],
    pub routes: [Id; 2],
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Aborted {
    pub subject: Subject,
}

/// Carries no authority on its own. Each proof still has a named verification
/// method, and currentness plus commit order belong to the owning transaction.
pub struct CheckedIntent {
    intent: Intent,
    digest: Id,
    devices: [Id; 2],
}

impl Intent {
    pub fn check(
        self,
        retained: &Predecessor,
        grants: [&VerifiedScopedGrant; 2],
    ) -> Result<CheckedIntent> {
        retained.validate()?;
        if self.request == [0; 16]
            || &self.prior != retained
            || self.history_boundary == [0; 32]
            || !distinct(self.next_epochs)
            || !distinct(self.next_routes)
            || self
                .next_epochs
                .iter()
                .any(|epoch| retained.epochs.contains(epoch))
            || retained.generation.checked_add(1) != Some(self.next_generation)
            || self.next_floors == retained.floors
        {
            return Err(Error::Binding);
        }
        let devices = signing_devices(retained, &self.next_floors, grants)?;
        let digest = wire::digest(INTENT, &wire::encode(&self, CONTROL_CAP)?);
        Ok(CheckedIntent {
            intent: self,
            digest,
            devices,
        })
    }
}

impl CheckedIntent {
    pub fn intent(&self) -> &Intent {
        &self.intent
    }

    pub fn select(&self, signing: &DeviceIdentity) -> Result<Signed<Subject>> {
        self.verify_signer(Role::Coordinator, signing)?;
        Signed::new(
            signing,
            CHOICE,
            self.subject(Role::Coordinator),
            CONTROL_CAP,
        )
    }

    pub fn verify_selection(&self, selection: &Signed<Subject>) -> Result<()> {
        if selection.data != self.subject(Role::Coordinator) {
            return Err(Error::Binding);
        }
        selection.verify(self.devices[Role::Coordinator.index()], CHOICE, CONTROL_CAP)
    }

    pub fn verify_signer(&self, role: Role, signer: &DeviceIdentity) -> Result<()> {
        if signer.device_id().as_bytes() == &self.devices[role.index()] {
            Ok(())
        } else {
            Err(Error::Binding)
        }
    }

    pub fn subject(&self, role: Role) -> Subject {
        Subject {
            request: self.intent.request,
            intent: self.digest,
            generation: self.intent.next_generation,
            role,
        }
    }

    pub fn verify_consent(
        &self,
        signed: &Signed<Consent>,
        role: Role,
        wall: u64,
        floor: u64,
    ) -> Result<()> {
        let claim = &signed.data;
        if claim.subject != self.subject(role)
            || claim.decision == 0
            || claim.decision < floor
            || !(claim.not_before..claim.expires).contains(&wall)
            || claim
                .expires
                .checked_sub(claim.not_before)
                .is_none_or(|ttl| ttl > CONSENT_WINDOW)
        {
            return Err(Error::Binding);
        }
        signed.verify(self.devices[role.index()], CONSENT, CONTROL_CAP)
    }

    pub fn consent(
        &self,
        signer: &DeviceIdentity,
        role: Role,
        decision: u64,
        wall: u64,
    ) -> Result<Signed<Consent>> {
        self.verify_signer(role, signer)?;
        if decision == 0 {
            return Err(Error::Binding);
        }
        let expires = wall.checked_add(CONSENT_WINDOW).ok_or(Error::Limit)?;
        Signed::new(
            signer,
            CONSENT,
            Consent {
                subject: self.subject(role),
                decision,
                not_before: wall,
                expires,
            },
            CONTROL_CAP,
        )
    }

    pub fn session(&self, signer: &DeviceIdentity, session: Session) -> Result<Signed<Session>> {
        let proof = Signed::new(signer, SESSION, session, CONTROL_CAP)?;
        self.verify_session(&proof, &proof.data)?;
        Ok(proof)
    }

    pub fn prepared(
        &self,
        signer: &DeviceIdentity,
        role: Role,
        stage: Id,
    ) -> Result<Signed<Prepared>> {
        self.verify_signer(role, signer)?;
        if stage == [0; 32] {
            return Err(Error::Binding);
        }
        Signed::new(
            signer,
            PREPARED,
            Prepared {
                subject: self.subject(role),
                stage,
                routes: self.intent.next_routes,
            },
            CONTROL_CAP,
        )
    }

    pub fn verify_session(&self, signed: &Signed<Session>, expected: &Session) -> Result<()> {
        if signed.data != *expected
            || expected.subject != self.subject(expected.subject.role)
            || !distinct(expected.endpoints)
            || !distinct(expected.challenges)
            || expected.exporter == [0; 32]
        {
            return Err(Error::Binding);
        }
        signed.verify(
            self.devices[expected.subject.role.index()],
            SESSION,
            CONTROL_CAP,
        )
    }

    pub fn verify_preparations(&self, prepared: [&Signed<Prepared>; 2]) -> Result<Id> {
        for role in [Role::Coordinator, Role::Partner] {
            self.verify_prepared(prepared[role.index()], role)?;
        }
        Ok(wire::digest(
            PREPARATIONS,
            &wire::encode(&prepared, CONTROL_CAP)?,
        ))
    }

    pub fn verify_prepared(&self, item: &Signed<Prepared>, role: Role) -> Result<()> {
        if item.data.subject != self.subject(role)
            || item.data.stage == [0; 32]
            || item.data.routes != self.intent.next_routes
        {
            return Err(Error::Binding);
        }
        item.verify(self.devices[role.index()], PREPARED, CONTROL_CAP)
    }

    pub fn verify_commit(
        &self,
        commit: &Signed<Committed>,
        role: Role,
        preparations: Id,
    ) -> Result<()> {
        let claim = &commit.data;
        if preparations == [0; 32]
            || claim.subject != self.subject(role)
            || claim.preparations != preparations
            || claim.epochs != self.intent.next_epochs
            || claim.routes != self.intent.next_routes
        {
            return Err(Error::Binding);
        }
        commit.verify(self.devices[role.index()], COMMITTED, CONTROL_CAP)
    }

    pub fn committed(
        &self,
        signer: &DeviceIdentity,
        role: Role,
        preparations: Id,
    ) -> Result<Signed<Committed>> {
        let proof = Signed::new(
            signer,
            COMMITTED,
            Committed {
                subject: self.subject(role),
                preparations,
                epochs: self.intent.next_epochs,
                routes: self.intent.next_routes,
            },
            CONTROL_CAP,
        )?;
        self.verify_commit(&proof, role, preparations)?;
        Ok(proof)
    }

    pub fn aborted(&self, signer: &DeviceIdentity, role: Role) -> Result<Signed<Aborted>> {
        self.verify_signer(role, signer)?;
        Signed::new(
            signer,
            ABORT,
            Aborted {
                subject: self.subject(role),
            },
            CONTROL_CAP,
        )
    }

    pub fn verify_abort(&self, aborted: &Signed<Aborted>, role: Role) -> Result<()> {
        if aborted.data.subject != self.subject(role) {
            return Err(Error::Binding);
        }
        aborted.verify(self.devices[role.index()], ABORT, CONTROL_CAP)
    }
}

fn signing_devices(
    retained: &Predecessor,
    expected: &[ScopedAuthorityFloor; 2],
    grants: [&VerifiedScopedGrant; 2],
) -> Result<[Id; 2]> {
    let mut devices = [[0; 32]; 2];
    for (index, grant) in grants.into_iter().enumerate() {
        if grant.floor() != expected[index] {
            return Err(Error::Binding);
        }
        grant
            .check_floor(retained.floors[index])
            .map_err(|_| Error::Binding)?;
        let (certificate, _) = grant.active_credential().map_err(|_| Error::Binding)?;
        devices[index] = *certificate.device_id().as_bytes();
    }
    if !distinct(devices) {
        return Err(Error::Binding);
    }
    Ok(devices)
}

fn distinct(ids: [Id; 2]) -> bool {
    !ids.contains(&[0; 32]) && ids[0] != ids[1]
}
