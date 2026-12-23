use super::*;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct LaneContribution {
    pub hello: Vec<u8>,
    pub proof: Vec<u8>,
    /// Role zero's Offer or role one's Grant. Each role writes its own slot.
    pub control: Vec<u8>,
}

impl LaneContribution {
    fn check_bytes(&self) -> Result<()> {
        ensure!(self.hello.len() <= 16 * 1024 && self.proof.len() <= 1024
            && self.control.len() <= 2048 && (self.proof.is_empty() || !self.hello.is_empty())
            && (self.control.is_empty() || !self.proof.is_empty()), "Неверная последовательность подготовки устройства");
        Ok(())
    }
}

fn control_offer_fields(offer: &wire::ParsedControl2, spec: &db::RuntimeContextSpec, c: Id, transcript: Id) -> Result<()> {
    offer.require_kind(1)?;
    let credential = wire::ParsedCredentialBundle::parse(&spec.credentials[0])?.verify_root()?;
    offer.verify(credential.certificate().device_id())?;
    let fields = offer.body().fields(8)?;
    ensure!(fields[0].fixed::<32>()? == c && fields[1].fixed::<32>()? == spec.certs[0]
        && fields[2].fixed::<32>()? == spec.certs[1] && fields[3].fixed::<32>()? == transcript,
        "Предложение новой сессии изменилось");
    Ok(())
}

fn open_offered_provider_profile(
    basis: (&db::RuntimeProfile, &db::RuntimeHead),
    spec: &db::RuntimeContextSpec,
    offer: Id,
) -> Result<(db::RuntimeProfile, db::RuntimeHead)> {
    ensure!(basis.1.role == 0 && spec.role == 0, "Неверная роль подготовки устройства");
    let credential = wire::ParsedCredentialBundle::parse(&spec.credentials[0])?.verify_root()?;
    let mut profile = basis.0.clone();
    profile.enrollment.certificate = credential.certificate().encode()?;
    let mut head = basis.1.clone();
    head.phase = 1;
    head.native_generation = 1;
    head.offer = Some(offer);
    head.grant = None;
    head.dialog = None;
    head.epoch = None;
    head.mode_ref = None;
    head.sid = None;
    Ok((profile, head))
}

/// A pending provider blob is sealed for the proposed local device; it is
/// never part of `LaneContribution` or of an outgoing peer packet.
pub(in crate::ordered_dialog::runtime2) fn advance_lane(
    old: &db::RuntimeSnapshot,
    spec: &db::RuntimeContextSpec,
    keys: &db::ScopedPairKeys,
    request: [u8; 16],
    endpoints: [Id; 2],
    locator_ref: Id,
    binding: Id,
    own: &mut LaneContribution,
    peer: &LaneContribution,
    provider: &mut Option<Vec<u8>>,
    wall: u64,
) -> Result<Option<db::ScopedAdvanceLane>> {
    stage_native_lane(
        (&old.profile, &old.head), spec, keys, request, endpoints, locator_ref, binding,
        own, peer, provider, wall,
    )
}

pub(in crate::ordered_dialog::runtime2) fn stage_native_lane(
    basis: (&db::RuntimeProfile, &db::RuntimeHead),
    spec: &db::RuntimeContextSpec,
    keys: &db::ScopedPairKeys,
    request: [u8; 16],
    endpoints: [Id; 2],
    locator_ref: Id,
    binding: Id,
    own: &mut LaneContribution,
    peer: &LaneContribution,
    provider: &mut Option<Vec<u8>>,
    wall: u64,
) -> Result<Option<db::ScopedAdvanceLane>> {
    own.check_bytes()?;
    peer.check_bytes()?;
    let c = basis.1.context;
    let role = usize::from(spec.role);
    ensure!(role <= 1 && spec.role == basis.1.role && endpoints[0] != endpoints[1], "Выбранная сессия устройства изменилась");
    let device = keys.signing();
    if own.hello.is_empty() {
        own.hello = successor_hello(c, spec, endpoints, locator_ref, binding, request, &device)?.raw().to_vec();
    }
    if peer.hello.is_empty() {
        return Ok(None);
    }
    let [a, b] = if role == 0 { [own.hello.as_slice(), peer.hello.as_slice()] }
        else { [peer.hello.as_slice(), own.hello.as_slice()] };
    let hellos = [wire::ParsedFrame2::parse(a)?, wire::ParsedFrame2::parse(b)?];
    let consent = wire::ParsedConsent2::parse(&spec.consent)?;
    for (index, hello) in hellos.iter().enumerate() {
        let fields = hello.body().value().fields(12)?;
        ensure!(hello.body().kind() == wire::FrameKind::Hello && hello.request() == request
            && fields[0].fixed::<32>()? == c && fields[1].uint()? == index as u64
            && fields[2].fixed::<32>()? == endpoints[index] && fields[3].fixed::<32>()? == endpoints[1 - index]
            && fields[7].bytes()? == spec.credentials[index] && fields[8].bytes()? == spec.membership
            && fields[9].fixed::<32>()? == consent.reference(), "Предложение новой сессии относится к другой связи");
        let credential = wire::ParsedCredentialBundle::parse(&spec.credentials[index])?.verify_root()?;
        hello.clone().verify(binding, credential.certificate().device_id())?;
    }
    let t = wire::initial_transcript2(binding, hellos[0].raw(), hellos[1].raw())?;
    if own.proof.is_empty() {
        own.proof = wire::ParsedFrame2::sign(wire::FrameBody2::proof(t, c, spec.certs)?, binding, request, &device)?.raw().to_vec();
    }
    if peer.proof.is_empty() { return Ok(None); }
    let [a, b] = if role == 0 { [own.proof.as_slice(), peer.proof.as_slice()] }
        else { [peer.proof.as_slice(), own.proof.as_slice()] };
    let proofs = [wire::ParsedFrame2::parse(a)?, wire::ParsedFrame2::parse(b)?];
    ensure!(proofs.iter().all(|proof| proof.request() == request), "Подтверждена другая сессия устройства");
    let (t, initial_pair) = successor_transcript(c, spec, binding, hellos.each_ref(), proofs.each_ref())?;
    if role == 0 && own.control.is_empty() {
        let (native, offer) = handshake::prepare_native_offer(c, spec.certs, t, &device)?;
        let (profile, head) = open_offered_provider_profile(basis, spec, offer.id())?;
        *provider = Some(native.seal(&profile, &head, &keys.encryption())?);
        own.control = offer.raw().to_vec();
    }
    let offer_raw = if role == 0 { &own.control } else { &peer.control };
    if offer_raw.is_empty() { return Ok(None); }
    let offer = wire::ParsedControl2::parse(offer_raw)?;
    control_offer_fields(&offer, spec, c, t)?;
    if role == 1 && own.control.is_empty() {
        let (native, grant) = handshake::prepare_native_grant(c, offer.id(), t, &device)?;
        let lane = seal_new_lane(basis.0, basis.1, spec.clone(), initial_pair, offer_raw.clone(), grant.raw().to_vec(), &native, keys, wall)?;
        own.control = grant.raw().to_vec();
        *provider = Some(lane.pre_native.clone());
        return Ok(Some(lane));
    }
    let grant_raw = if role == 0 { &peer.control } else { &own.control };
    if grant_raw.is_empty() { return Ok(None); }
    let mut selection = db::RuntimeSelection {
        initial_pair, selected_consent: spec.consent.clone(), offer: offer_raw.clone(), grant: grant_raw.clone(), proof: Vec::new(),
    };
    handshake::proof(&mut selection, c)?;
    handshake::selection_for_spec(spec, &selection, None)?;
    let pre_native = provider.clone().context("Подготовленное устройство недоступно")?;
    Ok(Some(db::ScopedAdvanceLane { spec: spec.clone(), selection, pre_native }))
}
