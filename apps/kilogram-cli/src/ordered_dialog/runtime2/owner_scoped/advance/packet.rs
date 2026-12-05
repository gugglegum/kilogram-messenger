use super::*;
use kilogram_protocol::groups_v1::Signed;

const DOMAIN: &[u8] = b"kilogram:scoped-advance:packet/v1\0";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Claim {
    scope: wire::ScopedIdentityScope,
    request: [u8; 16],
    offer: Id,
    ticket: Id,
    sender: Id,
    recipient: Id,
    content: Id,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdvancePacketProof(Signed<Claim>);

#[derive(Serialize, Deserialize)]
pub(crate) struct CompletedPermission {
    pub counterpart: wire::ScopedPairOffer,
    pub local: AdvanceApproval,
    pub remote: AdvanceApproval,
}

fn subject(offer: &wire::ScopedPairOffer, ticket: Id, sender: Id, recipient: Id, content: Id) -> Result<Claim> {
    ensure!(sender != recipient && ![ticket, sender, recipient, content].contains(&[0; 32]), "Неверная связь смены устройства");
    Ok(Claim { scope: offer.terms().scope, request: offer.terms().request, offer: offer.digest()?, ticket, sender, recipient, content })
}

impl AdvancePacketProof {
    pub(crate) fn verify(&self, offer: &wire::ScopedPairOffer, ticket: Id, sender: Id, recipient: Id, content: Id, wall: u64) -> Result<()> {
        ensure!(self.0.data == subject(offer, ticket, sender, recipient, content)?, "Подписан другой ответ о смене устройства");
        let signer = offer.verify(wall)?.active_credential()?.0.device_id();
        Ok(self.0.verify(*signer.as_bytes(), DOMAIN, 2048)?)
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn scope_advance_packet(
        &mut self, target: db::contacts::ContextRef, offer: &wire::ScopedPairOffer, prepared: Option<&PreparedAdvanceOffer>,
        completed: Option<&CompletedPermission>,
        continuation: Option<&CompletedPermission>,
        ticket: Id, sender: Id, recipient: Id, content: Id,
    ) -> Result<AdvancePacketProof> {
        let wall = now()?;
        let context = self.repository.resolve_context(target)?.ordinal();
        let account = self.repository.account_profile()?;
        let certificate = DeviceCertificate::decode_and_verify(&account.enrollment.certificate)?;
        let authority = kilogram_identity::AccountAuthoritySnapshot::decode_and_verify(&account.enrollment.authority)?;
        kilogram_identity::verify_device_authorization_with_snapshot(
            certificate.account_id(), &certificate, &authority, &kilogram_identity::DeviceCapability::MESSAGING,
        )?;
        ensure!(!hooks::load()?.authority_read_failure, "Полномочие устройства недоступно");
        let late = wall >= offer.terms().expires;
        let proof_wall = if late { offer.terms().expires.checked_sub(1).context("Срок смены устройства")? } else { wall };
        let pinned = offer.verify(proof_wall)?;
        let snapshot = self.snapshot(context)?;
        let credential = wire::ParsedCredentialBundle::parse(&snapshot.spec.credentials[usize::from(snapshot.head.role)])?.verify_root()?;
        let old = credential.scoped_grant().context("Контекстная переписка изменилась")?.floor();
        ensure!(db::scoped_context_index(context).is_some() && context % 2 == 0 && snapshot.head.context == offer.terms().wire[0]
            && pinned.check_pin(old.scope, old.authority).is_ok()
            && wall >= self.clock_high_water.load(Ordering::Acquire) && !self.stop.load(Ordering::Acquire),
            "Контекстная переписка изменилась");
        if late {
            ensure!(matches!(offer.terms().kind, wire::ScopedOfferKind::Advance { .. }),
                "Срок ссылки истёк");
            let decision = continuation.context("Ожидается ранее одобренная смена устройства")?;
            let (intent, pair) = wire::ScopedPairIntent::capture([offer, &decision.counterpart], proof_wall)?;
            let role = usize::from(snapshot.head.role);
            ensure!(role < 2 && intent.offers[role] == offer.digest()?, "Подтверждена другая сторона");
            let approvals = if role == 0 { [&decision.local, &decision.remote] } else { [&decision.remote, &decision.local] };
            AdvanceApproval::assemble(approvals, &intent, &pair)?;
            if self.repository.scoped_advance_outcome(target)? == Some(intent.request) {
                ensure!(!snapshot.scoped_authority_changed, "Контекстное устройство отозвано");
            } else {
                let basis = self.repository.scoped_advance_basis(target)?;
                for (index, known) in basis.known.into_iter().enumerate() {
                    pair.credential(index as u8)?.scoped_grant().context("Контекстное устройство изменилось")?.check_floor(known)?;
                }
            }
        }
        let device = if let Some(prepared) = prepared {
            ensure!(completed.is_none() && prepared.offer == offer.encode()?,
                "Предложение смены устройства изменилось");
            LocalScopedDevice::open_offer_keys(account.account, account.claim, offer, &prepared.sealed)?.keys().signing()
        } else {
            ensure!(old == pinned.floor(), "Смена устройства не подтверждена");
            if matches!(offer.terms().kind, wire::ScopedOfferKind::RenewPermission { .. }) {
                let completed = completed.context("Не подтверждено новое разрешение")?;
                let (intent, pair) = wire::ScopedPairIntent::capture([offer, &completed.counterpart], wall)?;
                let role = usize::from(snapshot.head.role);
                ensure!(role < 2 && intent.offers[role] == offer.digest()?,
                    "Подтверждена другая сторона разрешения");
                let approvals = if role == 0 { [&completed.local, &completed.remote] }
                    else { [&completed.remote, &completed.local] };
                let specs = AdvanceApproval::assemble(approvals, &intent, &pair)?;
                for (index, expected) in specs.iter().enumerate() {
                    let current = self.repository.snapshot(context + index as u8)?;
                    ensure!(current.head.context == intent.wire[index] && !current.scoped_authority_changed
                        && current.spec.credentials == expected.credentials
                        && current.spec.consent == expected.consent,
                        "Сохранено другое разрешение");
                }
            } else {
                ensure!(completed.is_none()
                    && self.repository.scoped_advance_outcome(target)? == Some(offer.terms().request),
                    "Смена устройства не подтверждена");
            }
            DeviceIdentity::from_secret_bytes(self.context_device(context)?.secret_bytes())
        };
        ensure!(pinned.active_credential()?.0.device_id() == device.device_id(), "Ключ предложения смены устройства изменился");
        Ok(AdvancePacketProof(Signed::new(&device, DOMAIN, subject(offer, ticket, sender, recipient, content)?, 2048)?))
    }
}
