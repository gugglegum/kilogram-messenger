use super::*;
use kilogram_protocol::groups_v1::Signed;

const DOMAIN: &[u8] = b"kilogram:scoped-advance:ready/v1\0";
const CAP: usize = 2048;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct ReadyClaim {
    scope: wire::ScopedIdentityScope,
    request: [u8; 16],
    role: u8,
    authorization: Id,
    wire: [Id; 2],
    epoch: [Id; 2],
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdvanceReady(Signed<ReadyClaim>);

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct StagedAdvanceReady {
    pub ready: AdvanceReady,
    pub endorsements: super::round::AdvanceEndorsements,
}

fn subject(authorization: &kilogram_identity::ScopedAuthorityAdvance, role: u8) -> Result<ReadyClaim> {
    let claim = authorization.claim();
    Ok(ReadyClaim {
        scope: claim.scope, request: claim.request, role, wire: claim.wire, epoch: claim.next_epochs,
        authorization: wire::hash(b"kilogram:scoped-advance:proof/v1\0", &postcard::to_allocvec(authorization)?),
    })
}

impl AdvanceReady {
    pub(super) fn verify_stage(&self, stage: &db::ScopedAdvanceStage, request: [u8; 16]) -> Result<()> {
        let role = 1 - stage.lanes[0].spec.role;
        let expected = subject(&stage.authorization, role)?;
        ensure!(expected.request == request && self.0.data == expected, "Собеседник подтвердил другую смену устройства");
        let credential = wire::ParsedCredentialBundle::parse(&stage.lanes[0].spec.credentials[usize::from(role)])?.verify_root()?;
        Ok(self.0.verify(*credential.certificate().device_id().as_bytes(), DOMAIN, CAP)?)
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn scope_advance_ready(
        &mut self, target: db::contacts::ContextRef, request: [u8; 16],
    ) -> Result<StagedAdvanceReady> {
        let wall = now()?;
        let stage = self.repository.scoped_advance_ready_stage(target, request, wall)?
            .context("Смена устройства уже завершена")?;
        let account = self.repository.account_profile()?;
        let certificate = DeviceCertificate::decode_and_verify(&account.enrollment.certificate)?;
        let authority = kilogram_identity::AccountAuthoritySnapshot::decode_and_verify(&account.enrollment.authority)?;
        kilogram_identity::verify_device_authorization_with_snapshot(certificate.account_id(), &certificate, &authority,
            &kilogram_identity::DeviceCapability::MESSAGING)?;
        ensure!(wall >= self.clock_high_water.load(Ordering::Acquire) && !self.stop.load(Ordering::Acquire)
            && !hooks::load()?.authority_read_failure, "Подтверждение устройства недоступно");
        let role = stage.lanes[0].spec.role;
        let proof = subject(&stage.authorization, role)?;
        let ready = AdvanceReady(Signed::new(&stage.local_keys.signing(), DOMAIN, proof, CAP)?);
        let [authority, peer, successor] = stage.authorization.endorsements();
        let endorsements = if role == stage.authorization.claim().role {
            super::round::AdvanceEndorsements { authority: authority.to_vec(), successor: successor.to_vec(), peer: Vec::new() }
        } else {
            super::round::AdvanceEndorsements { peer: peer.to_vec(), ..Default::default() }
        };
        Ok(StagedAdvanceReady { ready, endorsements })
    }

    pub(in crate::ordered_dialog::runtime2) fn scope_advance_finish(
        &mut self, target: db::contacts::ContextRef, request: [u8; 16], peer: AdvanceReady,
    ) -> Result<()> {
        let Some(stage) = self.repository.pending_scoped_advance(target)? else {
            ensure!(self.repository.scoped_advance_outcome(target)? == Some(request), "Смена устройства не подготовлена");
            return Ok(());
        };
        peer.verify_stage(&stage, request)?;
        self.activate_scoped_advance(target, request)
    }
}
