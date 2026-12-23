//! Stable confirmation inputs after both fresh native epochs are known.
//! The transport opening, endpoint and challenge remain in the session proof.
use super::*;

const ARCHIVE_VOTE: &[u8] = b"direct-recovery/1/archive-vote";
const ARCHIVE: &[u8] = b"direct-recovery/1/archive-boundary";

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct ArchiveVote {
    pub review: Id,
    pub role: Role,
    pub epochs: [Id; 2],
    pub bound: Id,
    pub revision: u64,
}

impl Review {
    pub fn archive_vote(
        &self,
        role: Role,
        grant: &VerifiedScopedGrant,
        signer: &DeviceIdentity,
        epochs: [Id; 2],
        bound: Id,
        revision: u64,
    ) -> Result<Signed<ArchiveVote>> {
        let data = ArchiveVote {
            review: self.digest()?,
            role,
            epochs,
            bound,
            revision,
        };
        let device = self.archive_voter(role, grant, &data, epochs)?;
        if signer.device_id().as_bytes() != &device {
            return Err(Error::Binding);
        }
        Signed::new(signer, ARCHIVE_VOTE, data, CONTROL_CAP)
    }

    fn archive_voter(
        &self,
        role: Role,
        grant: &VerifiedScopedGrant,
        vote: &ArchiveVote,
        epochs: [Id; 2],
    ) -> Result<Id> {
        if vote.review != self.digest()?
            || vote.role != role
            || vote.epochs != epochs
            || vote.bound == [0; 32]
            || vote.revision == 0
            || !distinct(epochs)
            || epochs.iter().any(|epoch| self.prior.epochs.contains(epoch))
            || grant.floor() != self.next[role.index()]
        {
            return Err(Error::Binding);
        }
        let (device, _) = grant.active_credential().map_err(|_| Error::Binding)?;
        Ok(*device.device_id().as_bytes())
    }

    pub fn final_intent(
        &self,
        grants: [&VerifiedScopedGrant; 2],
        votes: [&Signed<ArchiveVote>; 2],
        rehearsals: [&Signed<RehearsalVote>; 2],
        epochs: [Id; 2],
        wall: u64,
    ) -> Result<Intent> {
        for role in [Role::Coordinator, Role::Partner] {
            let index = role.index();
            let device = self.archive_voter(role, grants[index], &votes[index].data, epochs)?;
            votes[index].verify(device, ARCHIVE_VOTE, CONTROL_CAP)?;
            self.check_vote(role, grants[index], rehearsals[index], wall)?;
        }
        let capture = (self.digest()?, epochs, votes.map(|vote| vote.data));
        let intent = Intent {
            request: self.request,
            prior: self.prior.clone(),
            next_generation: self.prior.generation.checked_add(1).ok_or(Error::Binding)?,
            next_floors: self.next,
            next_epochs: epochs,
            history_boundary: wire::digest(ARCHIVE, &wire::encode(&capture, CONTROL_CAP)?),
            next_routes: rehearsals.map(|vote| vote.data.direction),
        };
        intent.clone().check(&self.prior, grants)?;
        Ok(intent)
    }
}
