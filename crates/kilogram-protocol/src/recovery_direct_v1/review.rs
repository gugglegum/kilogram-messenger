//! Stable exact card review before a recovery native lane exists.
//! This grants only private native-rehearsal scope to two verified holders.
use super::*;
use crate::recovery_route_v1::ReadKey;

const REVIEW: &[u8] = b"direct-recovery/1/joint-rehearsal-review";
const REHEARSAL: &[u8] = b"direct-recovery/1/native-rehearsal-vote";
const REVIEW_WINDOW_SECONDS: u64 = 10 * 60;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub request: RequestId,
    pub prior: Predecessor,
    pub next: [ScopedAuthorityFloor; 2],
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct RehearsalVote {
    pub review: Id,
    pub role: Role,
    pub direction: Id,
    pub decision: u64,
    pub not_before: u64,
    pub expires: u64,
}

impl Review {
    pub fn from_grants(
        prior: &Predecessor,
        request: RequestId,
        grants: [&VerifiedScopedGrant; 2],
    ) -> Result<Self> {
        prior.validate()?;
        if request == [0; 16] {
            return Err(Error::Binding);
        }
        let next = grants.map(VerifiedScopedGrant::floor);
        signing_devices(prior, &next, grants)?;
        if next == prior.floors {
            return Err(Error::Binding);
        }
        Ok(Self {
            request,
            prior: prior.clone(),
            next,
        })
    }

    pub fn digest(&self) -> Result<Id> {
        Ok(wire::digest(REVIEW, &wire::encode(self, CONTROL_CAP)?))
    }

    pub fn displayed(&self, decision: u64) -> Result<Id> {
        if decision == 0 {
            return Err(Error::Binding);
        }
        let subject = (self.digest()?, decision);
        Ok(wire::digest(
            b"direct-recovery/1/local-rehearsal-review",
            &wire::encode(&subject, CONTROL_CAP)?,
        ))
    }

    pub fn vote(
        &self,
        role: Role,
        grant: &VerifiedScopedGrant,
        signer: &DeviceIdentity,
        direction: &ReadKey,
        wall: u64,
        decision: u64,
    ) -> Result<Signed<RehearsalVote>> {
        let next = self.next[role.index()];
        let (device, _) = grant.active_credential().map_err(|_| Error::Binding)?;
        if grant.floor() != next || device.device_id() != signer.device_id() || decision == 0 {
            return Err(Error::Binding);
        }
        let vote = RehearsalVote {
            review: self.digest()?,
            role,
            direction: direction.commitment().map_err(|_| Error::Binding)?,
            decision,
            not_before: wall,
            expires: wall
                .checked_add(REVIEW_WINDOW_SECONDS)
                .ok_or(Error::Binding)?,
        };
        Signed::new(signer, REHEARSAL, vote, CONTROL_CAP)
    }

    pub fn check_vote(
        &self,
        role: Role,
        grant: &VerifiedScopedGrant,
        signed: &Signed<RehearsalVote>,
        wall: u64,
    ) -> Result<()> {
        let value = signed.data;
        if value.review != self.digest()?
            || value.role != role
            || grant.floor() != self.next[role.index()]
            || value.direction == [0; 32]
            || value.decision == 0
            || !(value.not_before..value.expires).contains(&wall)
            || value.expires - value.not_before > REVIEW_WINDOW_SECONDS
        {
            return Err(Error::Binding);
        }
        let (device, _) = grant.active_credential().map_err(|_| Error::Binding)?;
        signed.verify(*device.device_id().as_bytes(), REHEARSAL, CONTROL_CAP)
    }

    pub fn check_direction(signed: &Signed<RehearsalVote>, route: &ReadKey) -> Result<()> {
        if route.commitment().map_err(|_| Error::Binding)? != signed.data.direction {
            return Err(Error::Binding);
        }
        Ok(())
    }
}
