//! Stable opening of an exact pair of native preparations. Every subsequent
//! control stream still proves possession on its own actual exporter.
use super::*;

const OPENING: &[u8] = b"direct-recovery/1/native-rehearsal-opening";
const OPENED: &[u8] = b"direct-recovery/1/native-rehearsal-opened";
const CURRENT: &[u8] = b"direct-recovery/1/native-rehearsal-current-session";
const STATUS: &[u8] = b"direct-recovery/1/native-rehearsal-status";

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct NativeOpening {
    pub review: Id,
    pub request: RequestId,
    pub directions: [Id; 2],
    pub endpoints: [Id; 2],
    pub exporter: Id,
    pub not_before: u64,
    pub expires: u64,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct Opened {
    pub opening: Id,
    pub role: Role,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct RehearsalHello {
    pub pair: Id,
    pub subject: Subject,
    pub challenge: Id,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct RehearsalChallenge {
    pub subject: Subject,
    pub challenges: [Id; 2],
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RehearsalStatus {
    pub session: Session,
    pub opening: Option<Id>,
    pub paired: bool,
}

impl Review {
    pub fn session_subject(&self, role: Role) -> Result<Subject> {
        Ok(Subject {
            request: self.request,
            intent: self.digest()?,
            generation: self.prior.generation.checked_add(1).ok_or(Error::Binding)?,
            role,
        })
    }

    pub fn check_rehearsal_hello(&self, hello: &RehearsalHello, remote: Role) -> Result<()> {
        if hello.pair != self.prior.pair
            || hello.subject != self.session_subject(remote)?
            || hello.challenge == [0; 32]
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    fn continuation_device(&self, session: &Session, grant: &VerifiedScopedGrant) -> Result<Id> {
        let role = session.subject.role;
        if session.action != Action::Continue
            || session.subject != self.session_subject(role)?
            || grant.floor() != self.next[role.index()]
            || session.exporter == [0; 32]
            || !distinct(session.challenges)
            || !distinct(session.endpoints)
        {
            return Err(Error::Binding);
        }
        let (device, _) = grant.active_credential().map_err(|_| Error::Binding)?;
        Ok(*device.device_id().as_bytes())
    }

    pub fn prove_continuation(
        &self,
        session: Session,
        grant: &VerifiedScopedGrant,
        signing: &DeviceIdentity,
    ) -> Result<Signed<Session>> {
        if self.continuation_device(&session, grant)? != *signing.device_id().as_bytes() {
            return Err(Error::Binding);
        }
        Signed::new(signing, CURRENT, session, CONTROL_CAP)
    }

    pub fn verify_continuation(
        &self,
        expected: &Session,
        signed: &Signed<Session>,
        grant: &VerifiedScopedGrant,
    ) -> Result<()> {
        if &signed.data != expected {
            return Err(Error::Binding);
        }
        signed.verify(
            self.continuation_device(expected, grant)?,
            CURRENT,
            CONTROL_CAP,
        )
    }

    pub fn sign_rehearsal_status(
        &self,
        status: RehearsalStatus,
        grant: &VerifiedScopedGrant,
        signer: &DeviceIdentity,
    ) -> Result<Signed<RehearsalStatus>> {
        if self.continuation_device(&status.session, grant)? != *signer.device_id().as_bytes()
            || status.opening == Some([0; 32])
            || status.paired && status.opening.is_none()
        {
            return Err(Error::Binding);
        }
        Signed::new(signer, STATUS, status, CONTROL_CAP)
    }

    pub fn verify_rehearsal_status(
        &self,
        expected: &Session,
        signed: &Signed<RehearsalStatus>,
        grant: &VerifiedScopedGrant,
    ) -> Result<()> {
        if &signed.data.session != expected
            || signed.data.opening == Some([0; 32])
            || signed.data.paired && signed.data.opening.is_none()
        {
            return Err(Error::Binding);
        }
        signed.verify(
            self.continuation_device(expected, grant)?,
            STATUS,
            CONTROL_CAP,
        )
    }
}

impl NativeOpening {
    pub fn from_session(
        review: &Review,
        session: &Session,
        votes: [&Signed<RehearsalVote>; 2],
    ) -> Result<Self> {
        let [a, b] = votes.map(|row| row.data);
        let opening = Self {
            review: review.digest()?,
            request: review.request,
            directions: [a.direction, b.direction],
            endpoints: session.endpoints,
            exporter: session.exporter,
            not_before: a.not_before.max(b.not_before),
            expires: a.expires.min(b.expires),
        };
        opening.check_session(review, session)?;
        opening.check_votes(review, votes)?;
        Ok(opening)
    }

    pub fn digest(&self) -> Result<Id> {
        Ok(wire::digest(OPENING, &wire::encode(self, CONTROL_CAP)?))
    }

    pub fn check_session(&self, review: &Review, session: &Session) -> Result<()> {
        if self.review != review.digest()?
            || self.request != review.request
            || session.subject != review.session_subject(session.subject.role)?
            || session.action != Action::Continue
            || self.exporter == [0; 32]
            || self.exporter != session.exporter
            || !distinct(self.endpoints)
            || self.endpoints != session.endpoints
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn check_votes(&self, review: &Review, votes: [&Signed<RehearsalVote>; 2]) -> Result<()> {
        let [a, b] = votes.map(|row| row.data);
        if self.review != review.digest()?
            || self.request != review.request
            || a.review != self.review
            || b.review != self.review
            || a.role != Role::Coordinator
            || b.role != Role::Partner
            || !distinct(self.directions)
            || self.directions != [a.direction, b.direction]
            || self.not_before != a.not_before.max(b.not_before)
            || self.expires != a.expires.min(b.expires)
            || self.not_before >= self.expires
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn agree(
        &self,
        review: &Review,
        session: &Session,
        votes: [&Signed<RehearsalVote>; 2],
        signer: &DeviceIdentity,
        grant: &VerifiedScopedGrant,
        wall: u64,
    ) -> Result<Signed<Opened>> {
        self.check_session(review, session)?;
        self.check_votes(review, votes)?;
        let role = session.subject.role;
        review.check_vote(role, grant, votes[role.index()], wall)?;
        let (device, _) = grant.active_credential().map_err(|_| Error::Binding)?;
        if signer.device_id() != device.device_id()
            || !(self.not_before..self.expires).contains(&wall)
        {
            return Err(Error::Binding);
        }
        let ack = Opened {
            opening: self.digest()?,
            role,
        };
        Signed::new(signer, OPENED, ack, CONTROL_CAP)
    }

    pub fn verify_opened(
        &self,
        review: &Review,
        item: &Signed<Opened>,
        role: Role,
        grant: &VerifiedScopedGrant,
    ) -> Result<()> {
        if self.review != review.digest()?
            || item.data.role != role
            || item.data.opening != self.digest()?
            || grant.floor() != review.next[role.index()]
        {
            return Err(Error::Binding);
        }
        let (device, _) = grant.active_credential().map_err(|_| Error::Binding)?;
        item.verify(*device.device_id().as_bytes(), OPENED, CONTROL_CAP)
    }
}
