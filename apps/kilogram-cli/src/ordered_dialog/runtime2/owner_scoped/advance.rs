//! Provider preparation for a scoped Direct successor. Local credentials
//! and the pre-session provider never cross the peer control connection.
use super::*;
use crate::ordered_dialog::runtime2::native::Native2;

mod lane;
mod packet;
mod ready;
mod round;
pub(crate) use lane::LaneContribution;
pub(in crate::ordered_dialog::runtime2) use lane::stage_native_lane;
pub(crate) use packet::{AdvancePacketProof, CompletedPermission};
pub(crate) use ready::{AdvanceReady, StagedAdvanceReady};
pub(crate) use round::{AdvanceDraftBasis, AdvanceRound};

const ADVANCE_APPROVAL_TTL: u64 = 3600;
const ADVANCE_PERMISSION_TTL: u64 = 7 * 86400;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PreparedAdvanceOffer {
    pub offer: Vec<u8>,
    pub sealed: Vec<u8>,
    pub role: u8,
    pub locators: [Id; 2],
    pub former_devices: [Id; 2],
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdvanceApproval {
    pub intent: Id,
    pub credential: wire::ScopedPairConsent,
    pub consent: [Vec<u8>; 2],
    pub membership: Option<[Vec<u8>; 2]>,
}

pub(crate) fn advance_permission_start(expires: u64) -> u64 {
    expires.saturating_sub(ADVANCE_APPROVAL_TTL + 30)
}

pub(crate) fn advance_permission_end(expires: u64) -> Result<u64> {
    expires.checked_add(ADVANCE_PERMISSION_TTL - ADVANCE_APPROVAL_TTL)
        .context("Срок разрешения для нового устройства")
}

impl AdvanceApproval {
    pub(in crate::ordered_dialog::runtime2) fn assemble(
        approvals: [&Self; 2],
        intent: &wire::ScopedPairIntent,
        pair: &wire::ScopedPairBinding,
    ) -> Result<[db::RuntimeContextSpec; 2]> {
        let expected = intent.digest()?;
        ensure!(approvals.iter().all(|approval| approval.intent == expected)
            && approvals[1].membership.is_none(), "Подтверждена другая смена устройства");
        wire::ScopedPairConsent::verify_pair(approvals.map(|approval| &approval.credential), intent, pair)?;
        let membership = approvals[0].membership.as_ref().context("Состав не подтверждён первым устройством")?;
        let peers = [pair.credential(0)?, pair.credential(1)?];
        let spec = |index: usize| -> Result<_> {
            let [a, b] = approvals.map(|approval| <[u8; 64]>::try_from(approval.consent[index].as_slice()));
            let consent = pair.assemble_consent(index as u8, advance_permission_start(intent.expires),
                advance_permission_end(intent.expires)?, [a?, b?])?;
            wire::verify_membership(intent.wire[index], &peers, &membership[index])?;
            Ok(db::RuntimeContextSpec {
                role: 0,
                accounts: peers.each_ref().map(|peer| *peer.certificate().account_id().as_bytes()),
                certs: peers.each_ref().map(wire::RootVerifiedCredential::cert_ref),
                credentials: peers.each_ref().map(|peer| peer.raw().to_vec()),
                membership: membership[index].clone(), consent: consent.raw().to_vec(),
                own_locator: None, peer_locator: None, own_locator_revision: 0, peer_locator_revision: 0,
            })
        };
        Ok([spec(0)?, spec(1)?])
    }
}

pub(in crate::ordered_dialog::runtime2) fn successor_hello(
    context: Id,
    spec: &db::RuntimeContextSpec,
    endpoints: [Id; 2],
    locator: Id,
    transport_binding: Id,
    request: [u8; 16],
    device: &DeviceIdentity,
) -> Result<wire::ParsedFrame2> {
    let role = usize::from(spec.role);
    ensure!(role <= 1, "Роль новой сессии изменилась");
    let consent = wire::ParsedConsent2::parse(&spec.consent)?;
    let credential = wire::ParsedCredentialBundle::parse(&spec.credentials[role])?.verify_root()?;
    ensure!(consent.c() == context && credential.cert_ref() == spec.certs[role]
        && credential.certificate().device_id() == device.device_id(), "Ключ новой сессии изменился");
    let body = wire::FrameBody2::parse(wire::FrameKind::Hello, &wire::encode(&a([
        b(context), u(role as u64), b(endpoints[role]), b(endpoints[1 - role]),
        b(shared_admin::random::<32>()?), a([u(1)]), a([u(2)]), b(credential.raw()),
        b(&spec.membership), b(consent.reference()), b(locator), wire::Origin::Fresh.value(),
    ]), 96 * 1024)?)?;
    Ok(wire::ParsedFrame2::sign(body, transport_binding, request, device)?)
}

/// Both roles sign the established OD2 transcript with the credentials
/// that will own the next session. This preparation never changes a lease.
pub(in crate::ordered_dialog::runtime2) fn successor_transcript(
    context: Id,
    spec: &db::RuntimeContextSpec,
    binding: Id,
    hellos: [&wire::ParsedFrame2; 2],
    proofs: [&wire::ParsedFrame2; 2],
) -> Result<(Id, Vec<u8>)> {
    ensure!(hellos.iter().all(|hello| hello.binding() == binding)
        && proofs.iter().all(|proof| proof.binding() == binding), "Связь подготовки устройства изменилась");
    let transcript = wire::initial_transcript2(binding, hellos[0].raw(), hellos[1].raw())?;
    let pair = wire::encode(&a([u(2), b(transcript), b(hellos[0].raw()), b(hellos[1].raw()),
        b(proofs[0].raw()), b(proofs[1].raw())]), 192 * 1024)?;
    let peers = spec.credentials.each_ref().map(|bytes|
        wire::ParsedCredentialBundle::parse(bytes).and_then(|bundle| bundle.verify_root()));
    let [a, b] = peers;
    let consent = wire::ParsedConsent2::parse(&spec.consent)?;
    wire::verify_initial_pair2(context, &consent, &pair, &[a?, b?], &spec.membership)?;
    Ok((transcript, pair))
}

#[cfg(test)]
pub(in crate::ordered_dialog::runtime2) fn protect_successor_provider(
    old: &db::RuntimeSnapshot,
    spec: db::RuntimeContextSpec,
    initial_pair: Vec<u8>,
    offer: Vec<u8>,
    grant: Vec<u8>,
    native: &Native2,
    keys: &db::ScopedPairKeys,
    wall: u64,
) -> Result<db::ScopedAdvanceLane> {
    seal_new_lane(&old.profile, &old.head, spec, initial_pair, offer, grant, native, keys, wall)
}

fn seal_new_lane(
    profile: &db::RuntimeProfile,
    head: &db::RuntimeHead,
    spec: db::RuntimeContextSpec,
    initial_pair: Vec<u8>,
    offer: Vec<u8>,
    grant: Vec<u8>,
    native: &Native2,
    keys: &db::ScopedPairKeys,
    wall: u64,
) -> Result<db::ScopedAdvanceLane> {
    let mut selection = db::RuntimeSelection {
        initial_pair, selected_consent: spec.consent.clone(), offer, grant, proof: Vec::new(),
    };
    handshake::proof(&mut selection, head.context)?;
    let selection_check = handshake::selection_for_spec(&spec, &selection, None)?;
    ensure!(Some(selection_check.e()) != head.epoch && selection_check.c() == head.context,
        "Новая сессия устройства не подтверждена");
    let mut lane = db::ScopedAdvanceLane { spec, selection, pre_native: Vec::new() };
    let (profile, head) = lane.successor_state(profile, head, wall)?;
    lane.pre_native = native.seal(&profile, &head, &keys.encryption())?;
    Ok(lane)
}

impl Owner2 {
    fn scoped_transition_basis(&self, target: db::contacts::ContextRef, permission_only: bool) -> Result<db::ScopedAdvanceBasis> {
        Ok(if permission_only { self.repository.scoped_permission_basis(target)? }
            else { self.repository.scoped_advance_basis(target)? })
    }

    fn permission_renewal_kind(&mut self, target: db::contacts::ContextRef) -> Result<wire::ScopedOfferKind> {
        let context = self.repository.resolve_context(target)?.ordinal();
        ensure!(db::scoped_context_index(context).is_some() && context % 2 == 0,
            "Выберите основную контекстную переписку");
        let first = wire::ParsedConsent2::parse(&self.repository.snapshot(context)?.spec.consent)?.reference();
        let second = wire::ParsedConsent2::parse(&self.repository.snapshot(context + 1)?.spec.consent)?.reference();
        Ok(wire::ScopedOfferKind::RenewPermission { previous_consents: [first, second] })
    }

    pub(in crate::ordered_dialog::runtime2) fn inspect_advance_offer(
        &mut self, target: db::contacts::ContextRef, counterpart: &wire::ScopedPairOffer,
    ) -> Result<([Id; 2], u8)> {
        let basis = self.scoped_transition_basis(target, matches!(counterpart.terms().kind, wire::ScopedOfferKind::RenewPermission { .. }))?;
        let peer_role = 1 - basis.local_role;
        let former = kilogram_identity::ScopedGrant::decode(&basis.grants[usize::from(peer_role)])?;
        let next = counterpart.verify(now()?)?;
        next.check_pin(former.floor().scope, former.floor().authority)?;
        next.check_floor(basis.known[usize::from(peer_role)])?;
        let terms = counterpart.terms();
        let previous_device = match &terms.kind {
            wire::ScopedOfferKind::RenewPermission { .. } => terms.kind == self.permission_renewal_kind(target)?
                && next.floor() == former.floor(),
            _ => terms.kind == basis.offer_kind(peer_role)? && next.floor().revision > former.floor().revision,
        };
        ensure!(terms.scope == basis.scope && terms.wire == basis.wire && previous_device,
            "Предложение относится к другому устройству или позиции переписки");
        let device = |grant: &kilogram_identity::VerifiedScopedGrant| -> Result<_> {
            Ok(*grant.active_credential()?.0.device_id().as_bytes())
        };
        Ok(([device(&former)?, device(&next)?], basis.local_role))
    }

    pub(in crate::ordered_dialog::runtime2) fn prepare_advance_offer(
        &mut self,
        root_dir: &std::path::Path,
        target: db::contacts::ContextRef,
        request: [u8; 16],
        counterpart: Option<wire::ScopedPairOffer>,
        renew_permission: bool,
    ) -> Result<PreparedAdvanceOffer> {
        let renewal = counterpart.as_ref().map_or(renew_permission, |offer|
            matches!(offer.terms().kind, wire::ScopedOfferKind::RenewPermission { .. }));
        let basis = self.scoped_transition_basis(target, renewal)?;
        let context = self.repository.resolve_context(target)?.ordinal();
        let account = self.repository.account_profile()?;
        let root = AccountRootState::load(root_dir)?;
        let certificate = DeviceCertificate::decode_and_verify(&account.enrollment.certificate)?;
        ensure!(root.account_id().as_bytes() == &account.account && certificate.device_id() == self.device().device_id(),
            "Профиль подтверждения устройства изменился");
        let wall = now()?;
        ensure!(wall >= account.wall_high_water && !self.stop.load(Ordering::Acquire), "Подтверждение устройства недоступно");
        let keys = self.repository.scoped_pair_keys(context)?;
        let current = LocalScopedDevice::resume(kilogram_identity::ScopedGrant::decode(&basis.grants[usize::from(basis.local_role)])?, &keys)?;
        let (device, terms) = if let Some(remote) = counterpart {
            self.inspect_advance_offer(target, &remote)?;
            let terms = remote.terms().clone();
            ensure!(terms.request == request && basis.known[usize::from(basis.local_role)] == current.grant().floor(),
                "Предложение относится к другому устройству или позиции переписки");
            (current, terms)
        } else {
            let (next, kind) = if renew_permission {
                ensure!(basis.known[usize::from(basis.local_role)] == current.grant().floor(),
                    "Полномочие устройства изменилось");
                (current, self.permission_renewal_kind(target)?)
            } else {
                (current.successor(&root, &certificate, basis.known[usize::from(basis.local_role)].revision)?,
                    basis.offer_kind(basis.local_role)?)
            };
            (next, wire::ScopedOfferTerms {
                request, scope: basis.scope, wire: basis.wire, kind,
                displayed_name: None, expires: wall.checked_add(ADVANCE_APPROVAL_TTL).context("Срок смены устройства")?,
            })
        };
        let offer = device.offer(terms, wall)?;
        let sealed = device.protect_offer_keys(account.account, account.claim, &offer)?;
        let locator = |owner: &mut Self, c: u8| -> Result<Id> {
            let snapshot = owner.snapshot(c)?;
            let locator = snapshot.spec.own_locator.context("Прежний маршрут устройства недоступен")?;
            Ok(wire::ParsedRuntimeLocator2::parse(&locator)?.id())
        };
        let former = |role: usize| -> Result<Id> {
            let grant = kilogram_identity::ScopedGrant::decode(&basis.grants[role])?;
            Ok(*grant.active_credential()?.0.device_id().as_bytes())
        };
        let locators = if renewal { [[0; 32]; 2] }
            else { [locator(self, context)?, locator(self, context.checked_add(1).context("Вторая переписка недоступна")?)?] };
        Ok(PreparedAdvanceOffer { offer: offer.encode()?, sealed, role: basis.local_role, locators,
            former_devices: [former(0)?, former(1)?] })
    }

    pub(in crate::ordered_dialog::runtime2) fn approve_advance_offer(
        &mut self,
        root_dir: &std::path::Path,
        target: db::contacts::ContextRef,
        prepared: &PreparedAdvanceOffer,
        counterpart: &wire::ScopedPairOffer,
        displayed: Id,
    ) -> Result<AdvanceApproval> {
        let wall = now()?;
        let own = wire::ScopedPairOffer::decode(&prepared.offer)?;
        let basis = self.scoped_transition_basis(target, matches!(own.terms().kind, wire::ScopedOfferKind::RenewPermission { .. }))?;
        let (intent, pair) = wire::ScopedPairIntent::capture([&own, counterpart], wall)?;
        let role = basis.local_role;
        let expected_kind = match &own.terms().kind {
            wire::ScopedOfferKind::Advance { advancing_role, .. } => basis.offer_kind(*advancing_role)?,
            wire::ScopedOfferKind::RenewPermission { .. } => self.permission_renewal_kind(target)?,
            _ => anyhow::bail!("Выбрано приглашение другого типа"),
        };
        ensure!(intent.digest()? == displayed && own.terms().kind == expected_kind
            && own.terms().scope == basis.scope && own.terms().wire == basis.wire
            && intent.offers[usize::from(role)] == own.digest()?, "Показанная смена устройства изменилась");
        for index in [0_u8, 1] {
            let previous = kilogram_identity::ScopedGrant::decode(&basis.grants[usize::from(index)])?;
            let selected = pair.credential(index)?;
            let grant = selected.scoped_grant().context("Контекстное устройство изменилось")?;
            grant.check_pin(previous.floor().scope, previous.floor().authority)?;
            grant.check_floor(basis.known[usize::from(index)])?;
            if matches!(expected_kind, wire::ScopedOfferKind::RenewPermission { .. }) {
                ensure!(grant.floor() == previous.floor() && grant.floor() == basis.known[usize::from(index)],
                    "Обновление разрешения не меняет устройство");
            }
        }
        let account = self.repository.account_profile()?;
        ensure!(wall >= account.wall_high_water && !self.stop.load(Ordering::Acquire), "Подтверждение устройства недоступно");
        let root = AccountRootState::load(root_dir)?;
        let cert = DeviceCertificate::decode_and_verify(&account.enrollment.certificate)?;
        ensure!(root.account_id().as_bytes() == &account.account && cert.device_id() == self.device().device_id(),
            "Профиль подтверждения устройства изменился");
        let local = LocalScopedDevice::open_offer_keys(account.account, account.claim, &own, &prepared.sealed)?;
        let other = counterpart.verify(wall)?;
        let start = advance_permission_start(intent.expires);
        let end = advance_permission_end(intent.expires)?;
        let consent = |slot| -> Result<Vec<u8>> {
            let body = pair.consent_bytes(slot, start, end)?;
            Ok(local.sign_consent(&root, &cert, &body)?.to_vec())
        };
        let membership = if role == 0 {
            Some([local.membership(&root, &cert, &other, intent.wire[0])?,
                local.membership(&root, &cert, &other, intent.wire[1])?])
        } else { None };
        let consent = [consent(0)?, consent(1)?];
        let approval = local.consent(intent, role, &pair, wall)?;
        Ok(AdvanceApproval { intent: displayed, credential: approval, consent, membership })
    }

    pub(in crate::ordered_dialog::runtime2) fn renew_scoped_permission(
        &mut self, target: db::contacts::ContextRef, draft: &AdvanceDraftBasis,
    ) -> Result<()> {
        let wall = now()?;
        let own = wire::ScopedPairOffer::decode(&draft.prepared.offer)?;
        let (intent, pair) = wire::ScopedPairIntent::capture([&own, &draft.counterpart], wall)?;
        let wire::ScopedOfferKind::RenewPermission { previous_consents } = &own.terms().kind else {
            anyhow::bail!("Ожидается явное согласие на новое разрешение");
        };
        let basis = self.repository.scoped_permission_basis(target)?;
        ensure!(intent.scope == basis.scope && intent.wire == basis.wire && draft.prepared.role == basis.local_role
            && intent.offers[usize::from(basis.local_role)] == own.digest()?,
            "Переписка или разрешение изменились");
        for index in 0..2 {
            let previous = kilogram_identity::ScopedGrant::decode(&basis.grants[index])?;
            let current = pair.credential(index as u8)?;
            let current = current.scoped_grant().context("Контекстное устройство изменилось")?;
            ensure!(current.floor() == previous.floor() && current.floor() == basis.known[index],
                "Устройство изменилось или отозвано");
        }
        let consents = AdvanceApproval::assemble(draft.approvals.each_ref(), &intent, &pair)?
            .map(|spec| spec.consent);
        let context = self.repository.resolve_context(target)?.ordinal();
        let already = self.repository.snapshot(context)?.spec.consent == consents[0]
            && self.repository.snapshot(context + 1)?.spec.consent == consents[1];
        if already {
            return Ok(());
        }
        let operation = wire::hash(b"kg:scoped-permission:commit/v1\0", &intent.digest()?);
        let action = db::AccountOperation::RenewScopedPermission(Box::new(db::ScopedPermissionRenewal {
            target, previous_consents: *previous_consents, consents, wall,
        }));
        self.commit_scoped_registration(self.repository.generation(), operation, Some(intent.expires), action)?;
        self.invalidate_context(context);
        self.invalidate_context(context + 1);
        Ok(())
    }

    /// Validate protected preparation as a full authenticated protocol
    /// transcript, before handing the typed transition to the Vault.
    pub(in crate::ordered_dialog::runtime2) fn stage_scoped_advance(&mut self, stage: db::ScopedAdvanceStage) -> Result<()> {
        self.store_scoped_advance(stage, None)
    }

    fn store_scoped_advance(&mut self, stage: db::ScopedAdvanceStage, continuation: Option<&AdvanceReady>) -> Result<()> {
        let claim = stage.authorization.claim();
        let deadline = claim.expires;
        let start = claim.not_before;
        let wall = now()?;
        ensure!(start <= stage.wall && stage.wall <= wall && stage.wall < deadline, "Подтверждение устройства истекло");
        let late = wall >= deadline;
        if late {
            continuation.context("Ожидается подтверждение сохранённой смены устройства")?
                .verify_stage(&stage, claim.request)?;
        }
        let context = self.repository.resolve_context(stage.target)?.ordinal();
        ensure!(db::scoped_context_index(context).is_some() && context % 2 == 0
            && stage.target.context == claim.wire[0], "Контекст устройства изменился");
        if let Some(known) = self.repository.pending_scoped_advance(stage.target)?
            && known.authorization.claim().request == claim.request {
            let old = Zeroizing::new(postcard::to_allocvec(&known)?);
            let incoming = Zeroizing::new(postcard::to_allocvec(&stage)?);
            ensure!(*old == *incoming, "Изменены данные подготовленной смены устройства");
            return Ok(());
        }
        for (index, lane) in stage.lanes.iter().enumerate() {
            let ordinal = context.checked_add(index as u8).context("Вторая переписка недоступна")?;
            let old = self.snapshot(ordinal)?;
            let selection = handshake::selection_for_spec(&lane.spec, &lane.selection, None)?;
            ensure!(selection.c() == claim.wire[index] && selection.e() == claim.next_epochs[index],
                "Следующая сессия не совпадает с подтверждением устройства");
            let consent = wire::ParsedConsent2::parse(&lane.spec.consent)?;
            ensure!(consent.reference() == claim.permissions[index]
                && consent.interval().0 <= stage.wall && deadline <= consent.interval().1,
                "Срок нового разрешения изменился");
            let (profile, head) = lane.successor_state(&old.profile, &old.head, stage.wall)?;
            let provider = Native2::open(&profile, &head, &stage.local_keys.encryption(), &lane.pre_native)?;
            let offer = wire::ParsedControl2::parse(&lane.selection.offer)?;
            let grant = wire::ParsedControl2::parse(&lane.selection.grant)?;
            let curve = if head.role == 0 { offer.body().fields(8)?[5].fixed()? }
                else { grant.body().fields(8)?[4].fixed()? };
            ensure!(provider.account.curve_key() == curve && (head.role == 0
                || provider.reservation == Some((offer.id(), grant.id(), grant.body().fields(8)?[5].fixed()?, 0))),
                "Подготовленные ключи сессии изменились");
        }
        let operation = wire::hash(b"kg:scoped-advance:stage/v1\0", &postcard::to_allocvec(&stage.authorization)?);
        let generation = self.repository.generation();
        let action = if late {
            db::AccountOperation::ReconcileScopedAdvance { stage: Box::new(stage), wall }
        } else {
            db::AccountOperation::StageScopedAdvance(Box::new(stage))
        };
        self.commit_scoped_registration(generation, operation, (!late).then_some(deadline), action)
    }

    pub(in crate::ordered_dialog::runtime2) fn activate_scoped_advance(&mut self, target: db::contacts::ContextRef, request: [u8; 16]) -> Result<()> {
        let Some(stage) = self.repository.pending_scoped_advance(target)? else {
            ensure!(self.repository.scoped_advance_outcome(target)? == Some(request), "Смена устройства не подготовлена");
            return Ok(());
        };
        let claim = stage.authorization.claim();
        ensure!(claim.request == request, "Подтверждено другое изменение устройства");
        let context = self.repository.resolve_context(target)?.ordinal();
        let operation = wire::hash(b"kg:scoped-advance:activate/v1\0", &postcard::to_allocvec(&stage.authorization)?);
        let generation = self.repository.generation();
        let wall = now()?;
        self.commit_scoped_registration(generation, operation, None,
            db::AccountOperation::ActivateScopedAdvance { target, request, wall })?;
        self.reload_scoped_device(context)?;
        self.reload_scoped_device(context.checked_add(1).context("Вторая переписка недоступна")?)?;
        self.catalogue_changes.send_replace(());
        Ok(())
    }
}
