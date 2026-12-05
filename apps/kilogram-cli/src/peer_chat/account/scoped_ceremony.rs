//! Local confirmation and protected staging for a scoped Direct relationship.
use super::*;
use crate::ordered_dialog::runtime2::owner_scoped::LocalScopedDevice;
use kilogram_identity::{AccountRootState, DeviceCertificate};
use kilogram_protocol::ordered_dialog_v2 as wire;
use kilogram_state::indexed_dialog as db;

const CONTROL_PERIOD: u64 = 7 * 86400;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Approval {
    intent: wire::Id,
    device: wire::ScopedPairConsent,
    root_signatures: [Vec<u8>; 2],
    membership: Option<[Vec<u8>; 2]>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ceremony {
    card: wire::Id,
    slot: u8,
    own_offer: Vec<u8>,
    own_keys: Vec<u8>,
    peer_offer: Option<Vec<u8>>,
    own_approval: Option<Approval>,
    peer_approval: Option<Approval>,
}

impl Ceremony {
    pub(super) fn issue(
        host: &Host,
        card: wire::Id,
        slot: u8,
        kind: wire::ScopedOfferKind,
        name: Option<String>,
        received: Option<&wire::ScopedPairOffer>,
    ) -> Result<Self> {
        use crate::ordered_dialog::admin::random;
        let wall = consent::now()?;
        ensure!(host.scoped_enabled.load(Ordering::Acquire), "Контекстная идентичность недоступна");
        let terms = if let Some(received) = received {
            received.verify(wall)?;
            let mut answer = received.terms().clone();
            ensure!(answer.kind == kind, "Режим приглашения изменился");
            answer.displayed_name = name;
            answer
        } else {
            wire::ScopedOfferTerms {
                request: random()?,
                scope: wire::ScopedIdentityScope {
                    purpose: wire::ScopedPurpose::Direct,
                    id: random()?,
                    incarnation: random()?,
                },
                wire: [random()?, random()?],
                kind,
                displayed_name: name,
                expires: wall.checked_add(CONTROL_PERIOD.min(consent::requested_ttl()?))
                    .context("Срок приглашения")?,
            }
        };
        with_root(host, |root, certificate| {
            let device = LocalScopedDevice::issue(root, certificate, terms.scope)?;
            let offer = device.offer(terms, wall)?;
            let own_keys = device.protect_offer_keys(account(host), claim(host)?, &offer)?;
            Ok(Self {
                card,
                slot,
                own_offer: offer.encode()?,
                own_keys,
                peer_offer: received.map(wire::ScopedPairOffer::encode).transpose()?,
                own_approval: None,
                peer_approval: None,
            })
        })
    }

    pub(super) fn offer(&self) -> Result<wire::ScopedPairOffer> {
        Ok(wire::ScopedPairOffer::decode(&self.own_offer)?)
    }

    pub(super) fn payload(&self) -> (Vec<u8>, Option<Approval>) {
        (self.own_offer.clone(), self.own_approval.clone())
    }

    pub(super) fn subject(&self, wall: u64) -> Result<(wire::Id, wire::Id, wire::Id)> {
        let (intent, binding, role) = self.both(wall)?;
        let get = |role| -> Result<_> {
            let credential = binding.credential(role)?;
            Ok(*credential.certificate().account_id().as_bytes())
        };
        Ok((intent.digest()?, get(role)?, get(1 - role)?))
    }

    pub(super) fn ready_for_stage(&self) -> bool {
        self.own_approval.is_some() && self.peer_approval.is_some()
    }

    pub(super) fn cutover_digest(&self, legacy_role: u8) -> Result<wire::Id> {
        let offer = self.offer()?;
        let (intent, _, role) = self.both(offer.terms().expires.saturating_sub(1))?;
        Ok(cutover(&offer.terms().kind, Some(legacy_role), &intent, role)?
            .context("Прежнее поколение отсутствует")?.digest()?)
    }

    pub(super) fn set_peer(&mut self, peer: Vec<u8>, wall: u64) -> Result<bool> {
        if let Some(known) = &self.peer_offer {
            ensure!(known == &peer, "Собеседник или условия приглашения изменились");
            return Ok(false);
        }
        wire::ScopedPairIntent::capture([&self.offer()?, &wire::ScopedPairOffer::decode(&peer)?], wall)?;
        self.peer_offer = Some(peer);
        Ok(true)
    }

    pub(super) fn peer(&self) -> Result<Option<wire::ScopedPairOffer>> {
        self.peer_offer.as_deref().map(wire::ScopedPairOffer::decode).transpose().map_err(Into::into)
    }

    pub(super) fn local_approval(&self) -> bool {
        self.own_approval.is_some()
    }

    fn both(&self, wall: u64) -> Result<(wire::ScopedPairIntent, wire::ScopedPairBinding, u8)> {
        let own = self.offer()?;
        let peer = wire::ScopedPairOffer::decode(self.peer_offer.as_deref().context("Ожидается ответ собеседника")?)?;
        let (intent, binding) = wire::ScopedPairIntent::capture([&own, &peer], wall)?;
        let role = u8::from(intent.offers[0] != own.digest()?);
        Ok((intent, binding, role))
    }

    pub(super) fn confirm(&mut self, host: &Host, displayed: wire::Id) -> Result<()> {
        let wall = consent::now()?;
        let (intent, binding, role) = self.both(wall)?;
        ensure!(intent.digest()? == displayed, "Подтверждённое приглашение изменилось");
        if self.own_approval.is_some() {
            return Ok(());
        }
        let offer = self.offer()?;
        let local = LocalScopedDevice::open_offer_keys(account(host), claim(host)?, &offer, &self.own_keys)?;
        let (signatures, membership) = with_root(host, |root, cert| {
            let sign = |lane| -> Result<Vec<u8>> {
                let body = binding.consent_bytes(lane, start(intent.expires), intent.expires)?;
                Ok(local.sign_consent(root, cert, &body)?.to_vec())
            };
            // OD2 membership is issued by the canonical role zero Root.
            // Role one verifies and uses those exact bytes on both lanes.
            let membership = if role == 0 {
                let peer = self.peer()?.context("Ответ собеседника")?.verify(wall)?;
                let issue = |context| local.membership(root, cert, &peer, context);
                Some([issue(intent.wire[0])?, issue(intent.wire[1])?])
            } else {
                None
            };
            Ok(([sign(0)?, sign(1)?], membership))
        })?;
        self.own_approval = Some(Approval {
            intent: displayed,
            device: local.consent(intent, role, &binding, wall)?,
            root_signatures: signatures,
            membership,
        });
        Ok(())
    }

    pub(super) fn accept_proof(&mut self, proof: Approval, wall: u64) -> Result<bool> {
        if let Some(known) = &self.peer_approval {
            ensure!(known == &proof, "Собеседник прислал другое подтверждение");
            return Ok(false);
        }
        let (intent, binding, role) = self.both(wall)?;
        ensure!(proof.intent == intent.digest()? && proof.root_signatures.iter().all(|sig| sig.len() == 64),
            "Ответ подтверждает другое приглашение");
        proof.device.verify(&intent, 1 - role, &binding)?;
        for lane in [0_u8, 1] {
            binding.verify_consent_signature(lane, start(intent.expires), intent.expires, 1 - role,
                proof.root_signatures[usize::from(lane)].as_slice().try_into()?)?;
        }
        let credentials = [binding.credential(0)?, binding.credential(1)?];
        match (&proof.membership, role) {
            (Some(proofs), 1) => {
                for (bytes, context) in proofs.iter().zip(intent.wire) {
                    wire::verify_membership(context, &credentials, bytes)?;
                }
            }
            (None, 0) => (),
            _ => anyhow::bail!("Неверная роль автора подтверждения состава"),
        }
        self.peer_approval = Some(proof);
        Ok(true)
    }

    pub(super) fn prepare(&self, host: &Host, legacy_role: Option<u8>) -> Result<Prepared> {
        let offer = self.offer()?;
        let (intent, binding, role) = self.both(offer.terms().expires.saturating_sub(1))?;
        let local = LocalScopedDevice::open_offer_keys(account(host), claim(host)?, &offer, &self.own_keys)?;
        let own = self.own_approval.as_ref().context("Подтвердите отпечатки контекстной переписки")?;
        let remote = self.peer_approval.as_ref().context("Собеседник ещё не подтвердил отпечатки")?;
        let peer = wire::ScopedPairOffer::decode(self.peer_offer.as_deref().context("Ответ собеседника")?)?
            .verify(intent.expires.saturating_sub(1))?;
        let (approvals, grants) = if role == 0 {
            ([own, remote], [local.grant().encode()?, peer.encode()?])
        } else {
            ([remote, own], [peer.encode()?, local.grant().encode()?])
        };
        let cutover = cutover(&offer.terms().kind, legacy_role, &intent, role)?;
        let credentials = [binding.credential(0)?, binding.credential(1)?];
        let raw = credentials.each_ref().map(|value| value.raw().to_vec());
        let membership = approvals[0].membership.as_ref().context("Не подтверждён состав контекстной переписки")?;
        ensure!(approvals[1].membership.is_none(), "Неверная роль автора подтверждения состава");
        let specs = {
            let make = |lane: u8| -> Result<db::RuntimeContextSpec> {
                let [left, right] = approvals.map(|proof| <[u8; 64]>::try_from(proof.root_signatures[usize::from(lane)].as_slice()));
                let verified = binding.assemble_consent(lane, start(intent.expires), intent.expires, [left?, right?])?;
                let member = &membership[usize::from(lane)];
                wire::verify_membership(intent.wire[usize::from(lane)], &credentials, member)?;
                Ok(db::RuntimeContextSpec {
                    role,
                    accounts: credentials.each_ref().map(|v| *v.certificate().account_id().as_bytes()),
                    certs: credentials.each_ref().map(wire::RootVerifiedCredential::cert_ref),
                    credentials: raw.clone(),
                    membership: member.clone(),
                    consent: verified.raw().to_vec(),
                    own_locator: None,
                    peer_locator: None,
                    own_locator_revision: 0,
                    peer_locator_revision: 0,
                })
            };
            [make(0)?, make(1)?]
        };
        let prepare = db::ScopedPairPrepare {
            slot: self.slot,
            card: self.card,
            local_role: role,
            approvals: approvals.map(|proof| proof.device.clone()),
            grants,
            cutover,
            intent,
        };
        let sealed = local.protect_owner_keys(account(host), claim(host)?, &prepare)?;
        let install = db::ScopedPairInstall { slot: self.slot, card: self.card, request: prepare.intent.request, specs };
        Ok(Prepared { prepare, install, sealed })
    }
}

pub(super) struct Prepared {
    prepare: db::ScopedPairPrepare,
    install: db::ScopedPairInstall,
    sealed: Vec<u8>,
}

impl Prepared {
    pub(super) fn stage(&self, host: &Host, generation: u64) -> Result<()> {
        let intent = self.prepare.intent.digest()?;
        let operation = wire::hash(b"scoped-contact/1/prepare", &[self.prepare.card, intent].concat());
        host.client.blocking(json!({"op":"prepare-scoped-pair","generation":generation,
            "operation":artifact::hex(&operation),"preparation":self.prepare,"sealed":artifact::hex(&self.sealed)}))?;
        Ok(())
    }

    pub(super) fn activate(&self, host: &Host, generation: u64) -> Result<()> {
        let intent = self.prepare.intent.digest()?;
        let operation = wire::hash(b"scoped-contact/1/activate", &[self.prepare.card, intent].concat());
        host.client.blocking(json!({"op":"install-scoped-pair","generation":generation,
            "operation":artifact::hex(&operation),"install":self.install}))?;
        Ok(())
    }
}

fn cutover(
    kind: &wire::ScopedOfferKind, legacy_role: Option<u8>, intent: &wire::ScopedPairIntent, role: u8,
) -> Result<Option<wire::ScopedCutoverIntent>> {
    match (kind, legacy_role) {
        (wire::ScopedOfferKind::Fresh, None) => Ok(None),
        (wire::ScopedOfferKind::Upgrade { legacy_wire, legacy_certs }, Some(old @ 0..=1)) => {
            let roles = if old == role { [0, 1] } else { [1, 0] };
            Ok(Some(wire::ScopedCutoverIntent {
                request: intent.request,
                legacy_wire: *legacy_wire,
                legacy_certs: *legacy_certs,
                scope: intent.scope,
                scoped_wire: intent.wire,
                scoped_grants: intent.grants,
                scoped_roles: roles,
                expires: intent.expires,
            }))
        }
        _ => anyhow::bail!("Прежняя переписка изменилась"),
    }
}

fn start(expires: u64) -> u64 {
    expires.saturating_sub(CONTROL_PERIOD + 30)
}

fn account(host: &Host) -> wire::Id {
    *host.doc.public.account_id.as_bytes()
}

fn claim(host: &Host) -> Result<wire::Id> {
    kilogram_runtime_ipc::ordered2::id(&host.doc.public.claim)
}

fn with_root<T>(
    host: &Host,
    op: impl FnOnce(&AccountRootState, &DeviceCertificate) -> Result<T>,
) -> Result<T> {
    host.ui.check_open()?;
    let _guard = host.signer.lock().map_err(|_| anyhow::anyhow!("Хранилище полномочий занято"))?;
    host.ui.check_open()?;
    let root = AccountRootState::load(&host.doc.public.account_root_dir)?;
    let raw = model::read(&host.doc.public.certificate_file, 4096)?;
    let certificate = DeviceCertificate::decode_and_verify(&raw)?;
    ensure!(root.account_id() == host.doc.public.account_id && certificate.account_id() == root.account_id()
        && certificate.device_id() == host.doc.public.device_id, "Устройство профиля изменилось");
    op(&root, &certificate)
}
