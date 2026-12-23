//! Pre-Prepare negotiation runs only within the independently confirmed
//! predecessor contact and uses the existing control endpoint and permits.
use super::*;
use kilogram_protocol::ordered_dialog_v2 as wire;
use scoped_ceremony::{Approval, Ceremony};
use super::super::desktop::ScopedUpgradeView;
use kilogram_state::indexed_dialog::ScopedCutoverDecision;

pub(super) const ALPN: &[u8] = b"kilogram/peer-scoped-upgrade/1";
const CAP: usize = 48 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    profile: String,
    card: String,
    old_role: u8,
    seal_requested: bool,
    proposal: Vec<u8>,
    ceremony: Option<Ceremony>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    version: u8,
    token: String,
    packet: Packet,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    opening: wire::Id,
    own_offer: Vec<u8>,
    approval: Option<Approval>,
}

struct Predecessor {
    slot: u8,
    role: u8,
    wire: [wire::Id; 2],
    certs: [wire::Id; 2],
}

impl Predecessor {
    fn kind(&self) -> wire::ScopedOfferKind {
        wire::ScopedOfferKind::Upgrade { legacy_wire: self.wire, legacy_certs: self.certs }
    }
}

fn predecessor(host: &Host, card: &str, pair: &Pair) -> Result<Predecessor> {
    host.ui.check_open()?;
    ensure!(host.scoped_enabled.load(Ordering::Acquire), "Контекстная идентичность недоступна");
    let catalogue = host.catalogue()?;
    let (slot, indexed) = catalogue["pairs"].as_array().context("Список собеседников")?.iter()
        .enumerate().find(|(_, entry)| entry["relationship"] == card).context("Собеседник изменился")?;
    ensure!(indexed["active"] == true && indexed["approved"] == true, "Сначала подтвердите собеседника");
    let target = host.target(card, 0, pair)?;
    let read = host.client.blocking(json!({"op":"context-status","target":target}))?;
    ensure!(read["phase"] == 3 && read["active"] == true && read["permission_current"] == true,
        "Действующее разрешение прежней переписки требуется для перехода");
    let role = read["role"].as_u64().filter(|role| *role <= 1).context("Роль прежней переписки")? as u8;
    let id = kilogram_runtime_ipc::ordered2::id;
    let own = id(catalogue["certificate"].as_str().context("Отпечаток своего устройства")?)?;
    let remote = id(indexed["peer"]["certificate"].as_str().context("Отпечаток собеседника")?)?;
    let certs = if role == 0 { [own, remote] } else { [remote, own] };
    Ok(Predecessor { slot: slot.try_into()?, role, wire: [id(&pair.contexts[0])?, id(&pair.contexts[1])?], certs })
}

impl State {
    fn load(host: &Host, pair: &Pair, card: &str) -> Result<Option<Self>> {
        let path = pair.home.join("scoped-upgrade.sealed");
        if !path.try_exists()? {
            return Ok(None);
        }
        let raw = model::read(&path, CAP)?;
        let state: Self = postcard::from_bytes(&account_network::unprotect(&raw)?)?;
        ensure!(state.card == card && state.profile == host.doc.public.claim && state.old_role <= 1, "Сохранённое предложение принадлежит другой переписке");
        state.opening()?;
        Ok(Some(state))
    }

    fn save(&self, pair: &Pair) -> Result<()> {
        let raw = Zeroizing::new(postcard::to_allocvec(self)?);
        let sealed = account_network::protect(&raw)?;
        ensure!(sealed.len() <= CAP, "Размер сохранённого предложения превышен");
        atomic(&pair.home.join("scoped-upgrade.sealed"), &sealed)
    }

    fn opening(&self) -> Result<wire::ScopedPairOffer> {
        Ok(wire::ScopedPairOffer::decode(&self.proposal)?)
    }

    fn packet(&self) -> Result<Option<Packet>> {
        Ok(if let Some(ceremony) = &self.ceremony {
            let (own_offer, approval) = ceremony.payload();
            Some(Packet { opening: self.opening()?.digest()?, own_offer, approval })
        } else {
            None
        })
    }

    fn view(&self, wall: u64) -> Result<ScopedUpgradeView> {
        let offer = self.opening()?;
        let wire::ScopedOfferKind::Upgrade { legacy_certs, .. } = &offer.terms().kind else {
            anyhow::bail!("Предложение не является переходом")
        };
        let subject = self.ceremony.as_ref().and_then(|current| current.subject(wall).ok());
        let other = self.ceremony.as_ref().and_then(|current| current.peer().ok().flatten())
            .or_else(|| if self.ceremony.is_none() { Some(offer.clone()) } else { None });
        Ok(ScopedUpgradeView {
            card: self.card.clone(),
            offer: artifact::hex(&offer.digest()?),
            displayed: subject.map(|(intent, _, _)| artifact::hex(&intent)),
            own: subject.map(|(_, own, _)| artifact::hex(&own)),
            peer: subject.map(|(_, _, peer)| artifact::hex(&peer)),
            peer_name: other.and_then(|candidate| candidate.terms().displayed_name.clone()),
            old_own: artifact::hex(&legacy_certs[usize::from(self.old_role)]),
            old_peer: artifact::hex(&legacy_certs[usize::from(1 - self.old_role)]),
            expires: offer.terms().expires,
            waiting: self.ceremony.as_ref().is_some_and(Ceremony::local_approval),
            reply_needed: self.ceremony.is_none(),
            expired: wall >= offer.terms().expires,
            may_decline: false,
            may_seal: false,
        })
    }
}

pub(super) fn project(host: &Host, card: &str, pair: &Pair) -> Result<Option<ScopedUpgradeView>> {
    let _guard = pair.upgrade.lock().map_err(|_| anyhow::anyhow!("Переход занят"))?;
    let Some(current) = State::load(host, pair, card)? else { return Ok(None); };
    let mut view = current.view(consent::now()?)?;
    let target = host.target(card, 0, pair)?;
    let value = host.client.blocking(json!({"op":"scoped-cutover-status","target":target}))?;
    view.may_decline = value["state"] == "prepared" && value["local"].is_null();
    view.may_seal = view.may_decline && !view.expired && !current.seal_requested;
    Ok(Some(view))
}

pub(super) fn begin(host: &Host, card: &str, pair: &Pair, name: String) -> Result<()> {
    let _guard = pair.upgrade.lock().map_err(|_| anyhow::anyhow!("Переход занят"))?;
    let prior = predecessor(host, card, pair)?;
    if let Some(old) = State::load(host, pair, card)? {
        let target = host.target(card, 0, pair)?;
        let stage = host.client.blocking(json!({"op":"scoped-cutover-status","target":target}))?;
        ensure!(stage["state"] == "refused"
            || old.opening()?.terms().expires <= consent::now()? && stage["state"] == "absent",
            "У этой переписки уже есть предложение");
    }
    let name = (!name.trim().is_empty()).then_some(name);
    let local = Ceremony::issue(host, kilogram_runtime_ipc::ordered2::id(card)?, prior.slot, prior.kind(), name, None)?;
    State { profile: host.doc.public.claim.clone(), card: card.into(), old_role: prior.role, seal_requested: false,
        proposal: local.offer()?.encode()?, ceremony: Some(local) }.save(pair)?;
    host.changes.notify_one();
    Ok(())
}

pub(super) fn respond_to_offer(host: &Host, card: &str, pair: &Pair, displayed: &str, name: String) -> Result<()> {
    let _guard = pair.upgrade.lock().map_err(|_| anyhow::anyhow!("Переход занят"))?;
    let prior = predecessor(host, card, pair)?;
    let mut current = State::load(host, pair, card)?.context("Предложение больше недоступно")?;
    let offer = current.opening()?;
    ensure!(artifact::hex(&offer.digest()?) == displayed && current.ceremony.is_none() && current.old_role == prior.role, "Показанное предложение изменилось");
    let name = (!name.trim().is_empty()).then_some(name);
    current.ceremony = Some(Ceremony::issue(host, kilogram_runtime_ipc::ordered2::id(card)?, prior.slot, prior.kind(), name, Some(&offer))?);
    current.save(pair)?;
    host.changes.notify_one();
    Ok(())
}

pub(super) fn confirm(host: &Host, card: &str, pair: &Pair, shown: &str) -> Result<()> {
    let _guard = pair.upgrade.lock().map_err(|_| anyhow::anyhow!("Переход занят"))?;
    let _prior = predecessor(host, card, pair)?;
    let mut state = State::load(host, pair, card)?.context("Предложение больше недоступно")?;
    state.ceremony.as_mut().context("Сначала откройте приглашение")?
        .confirm(host, kilogram_runtime_ipc::ordered2::id(shown)?)?;
    state.save(pair)?;
    host.changes.notify_one();
    Ok(())
}

pub(super) fn decline(host: &Host, card: &str, pair: &Pair, shown: &str) -> Result<()> {
    let _guard = pair.upgrade.lock().map_err(|_| anyhow::anyhow!("Переход занят"))?;
    let current = State::load(host, pair, card)?.context("Предложение больше недоступно")?;
    ensure!(artifact::hex(&current.opening()?.digest()?) == shown, "Показанное предложение изменилось");
    let target = host.target(card, 0, pair)?;
    let stage = host.client.blocking(json!({"op":"scoped-cutover-status","target":target}))?;
    let intent = stage["intent"].as_str().context("Переход ещё не подготовлен")?;
    ensure!(stage["state"] == "prepared" && stage["local"].is_null(), "Решение о переходе уже сохранено");
    host.client.blocking(json!({"op":"scoped-cutover-decide","target":target,"intent":intent,"decline":true}))?;
    host.changes.notify_one();
    Ok(())
}

pub(super) fn seal(host: &Host, card: &str, pair: &Pair, shown: &str) -> Result<()> {
    let _guard = pair.upgrade.lock().map_err(|_| anyhow::anyhow!("Переход занят"))?;
    let _prior = predecessor(host, card, pair)?;
    let mut current = State::load(host, pair, card)?.context("Предложение больше недоступно")?;
    ensure!(artifact::hex(&current.opening()?.digest()?) == shown
        && consent::now()? < current.opening()?.terms().expires, "Показанное предложение изменилось");
    let target = host.target(card, 0, pair)?;
    let stage = host.client.blocking(json!({"op":"scoped-cutover-status","target":target}))?;
    ensure!(stage["state"] == "prepared" && stage["local"].is_null(), "Решение о переходе уже сохранено");
    current.seal_requested = true;
    current.save(pair)?;
    host.changes.notify_one();
    Ok(())
}

fn apply(host: &Host, card: &str, pair: &Pair, packet: Packet) -> Result<Option<Packet>> {
    let _guard = pair.upgrade.lock().map_err(|_| anyhow::anyhow!("Переход занят"))?;
    let previous = predecessor(host, card, pair)?;
    let wall = consent::now()?;
    let offer = wire::ScopedPairOffer::decode(&packet.own_offer)?;
    offer.verify(wall)?;
    ensure!(offer.terms().kind == previous.kind(), "Получено предложение для другой прежней переписки");
    let mut state = match State::load(host, pair, card)? {
        Some(state) => state,
        None => {
            ensure!(packet.opening == offer.digest()? && packet.approval.is_none(), "Неизвестный ответ о переходе");
            let state = State { profile: host.doc.public.claim.clone(), card: card.into(), old_role: previous.role,
                seal_requested: false, proposal: packet.own_offer, ceremony: None };
            state.save(pair)?;
            host.changes.notify_one();
            return Ok(None);
        }
    };
    ensure!(state.opening()?.digest()? == packet.opening && state.old_role == previous.role, "Получен ответ на другое предложение");
    if let Some(local) = state.ceremony.as_mut() {
        let changed = local.set_peer(packet.own_offer, wall)?;
        let proof = packet.approval.map(|proof| local.accept_proof(proof, wall)).transpose()?.unwrap_or(false);
        if changed || proof {
            state.save(pair)?;
            host.changes.notify_one();
        }
    }
    state.packet()
}

pub(super) fn progress(host: &Host, card: &str, pair: &Pair) -> Result<()> {
    let _guard = pair.upgrade.lock().map_err(|_| anyhow::anyhow!("Переход занят"))?;
    let Some(state) = State::load(host, pair, card)? else { return Ok(()); };
    let Some(local) = state.ceremony.as_ref().filter(|v| v.ready_for_stage()) else { return Ok(()); };
    let target = host.target(card, 0, pair)?;
    let mut old = host.client.blocking(json!({"op":"scoped-cutover-status","target":target}))?;
    if old["state"] == "ready" || old["state"] == "refused" { return Ok(()); }
    let intent = artifact::hex(&local.cutover_digest(state.old_role)?);
    let generation = || -> Result<u64> { host.catalogue()?["generation"].as_u64().context("Состояние каталога") };
    if old["state"] == "absent" {
        if consent::now()? >= state.opening()?.terms().expires { return Ok(()); }
        predecessor(host, card, pair)?;
        local.prepare(host, Some(state.old_role))?.stage(host, generation()?)?;
        old = host.client.blocking(json!({"op":"scoped-cutover-status","target":target}))?;
    }
    ensure!(old["intent"] == intent, "Сохранён другой переход");
    let own: Option<ScopedCutoverDecision> = serde_json::from_value(old["local"].clone())?;
    let remote: Option<ScopedCutoverDecision> = serde_json::from_value(old["peer"].clone())?;
    let remote_refused = matches!(remote, Some(ScopedCutoverDecision::Refuse(_)));
    if own.is_none() {
        let decline = remote_refused || consent::now()? >= state.opening()?.terms().expires;
        if !decline {
            if !state.seal_requested { return Ok(()); }
            let has_unresolved = pair.with_messenger(host, card, |messenger| {
                Ok(messenger.projection().has_unsettled_original())
            })?;
            if has_unresolved { return Ok(()); }
        }
        host.client.blocking(json!({"op":"scoped-cutover-decide","target":target,"intent":intent,"decline":decline}))?;
        host.changes.notify_one();
        return Ok(());
    }
    match (own, remote) {
        (Some(ScopedCutoverDecision::Seal(_)), Some(ScopedCutoverDecision::Seal(_))) => {
            local.prepare(host, Some(state.old_role))?.activate(host, generation()?)?;
            host.changes.notify_one();
        }
        (Some(_), Some(_)) => {
            host.client.blocking(json!({"op":"scoped-cutover-retire","target":target,"intent":intent}))?;
            host.changes.notify_one();
        }
        _ => {}
    }
    Ok(())
}

async fn receive(recv: &mut iroh::endpoint::RecvStream) -> Result<Vec<u8>> {
    Ok(timeout(Duration::from_secs(10), recv.read_to_end(CAP)).await??)
}

async fn send(stream: &mut iroh::endpoint::SendStream, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= CAP, "Scoped control packet cap");
    timeout(Duration::from_secs(10), stream.write_all(&bytes)).await??;
    stream.finish()?;
    Ok(())
}

pub(super) async fn serve(host: Arc<Host>, connection: &iroh::endpoint::Connection) -> Result<()> {
    let peer = connection.remote_id();
    let (mut output, mut input) = timeout(Duration::from_secs(10), connection.accept_bi()).await??;
    let request: Exchange = serde_json::from_slice(&receive(&mut input).await?)?;
    ensure!(request.version == 1, "Scoped control version");
    let response = tokio::task::spawn_blocking(move || -> Result<_> {
        let peers = host.snapshot()?;
        let mut selected = None;
        for (card, pair) in peers {
            let matched = {
                let local = pair.local.lock().map_err(|_| anyhow::anyhow!("Собеседник недоступен"))?;
                local.ready && local.state.peer.as_deref() == Some(&peer.to_string()) && same_token(&request.token, &local.state.token)
            };
            if matched {
                ensure!(selected.is_none(), "Ambiguous scoped contact capability");
                selected = Some((card, pair));
            }
        }
        let (card, pair) = selected.context("Контекстный переход требует подтверждённого собеседника")?;
        apply(&host, &card, &pair, request.packet)
    }).await??;
    send(&mut output, &response).await?;
    let _ = timeout(Duration::from_secs(1), output.stopped()).await;
    Ok(())
}

pub(super) async fn sync(host: Arc<Host>, card: String, pair: Arc<Pair>, endpoint: &Endpoint,
    address: EndpointAddr, token: String) -> Result<()> {
    let (scope_host, contact, scope_card) = (host.clone(), pair.clone(), card.clone());
    let request = tokio::task::spawn_blocking(move || -> Result<_> {
        let _guard = contact.upgrade.lock().map_err(|_| anyhow::anyhow!("Переход занят"))?;
        let Some(state) = State::load(&scope_host, &contact, &scope_card)? else { return Ok(None); };
        if consent::now()? >= state.opening()?.terms().expires { return Ok(None); }
        Ok(state.packet()?.map(|packet| Exchange { version: 1, token, packet }))
    }).await??;
    let Some(request) = request else { return Ok(()); };
    host.check_fixture_control_peer(&address)?;
    let connection = timeout(Duration::from_secs(5), endpoint.connect(address, ALPN)).await??;
    let _close = ControlConnection(connection.clone());
    control_route(&connection, host.policy, &host.ui, "scoped-upgrade").await?;
    let (mut output, mut input) = timeout(Duration::from_secs(10), connection.open_bi()).await??;
    send(&mut output, &request).await?;
    let response: Option<Packet> = serde_json::from_slice(&receive(&mut input).await?)?;
    if let Some(response) = response {
        tokio::task::spawn_blocking(move || -> Result<()> {
            apply(&host, &card, &pair, response)?;
            progress(&host, &card, &pair)
        }).await??;
    }
    Ok(())
}
