//! Scoped-only peer setup. The ticket is a bearer invitation for one operation.
//! The pinned offer is fetched and verified before the first local signature.
use super::*;
use super::super::desktop::{ScopedInviteView, ScopedLink};
use kilogram_protocol::ordered_dialog_v2 as wire;
use scoped_ceremony::{Approval, Ceremony};

pub(super) const ALPN: &[u8] = b"kilogram/peer-scoped-invite/1";
const CONTROL_CAP: usize = 48 * 1024;
const STORE_CAP: usize = 160 * 1024;
const PREFIX: &str = "kilogram://scoped/";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    version: u8,
    endpoint: EndpointAddr,
    token: String,
    offer: String,
    expires: u64,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.token.zeroize();
    }
}

impl Ticket {
    fn parse(value: &str, host: &Host) -> Result<Self> {
        ensure!(value.len() <= 16 * 1024, "Размер приглашения превышен");
        let bytes = Zeroizing::new(URL_SAFE_NO_PAD.decode(value.strip_prefix(PREFIX)
            .context("Ожидается контекстное приглашение")?)?);
        let ticket: Self = serde_json::from_slice(&bytes)?;
        ticket.check(host)?;
        Ok(ticket)
    }

    fn check(&self, host: &Host) -> Result<()> {
        let wall = consent::now()?;
        ensure!(self.version == 1 && self.endpoint.addrs.len() <= 16 && wall < self.expires,
            "Версия или срок контекстного приглашения");
        kilogram_runtime_ipc::ordered2::id(&self.token)?;
        kilogram_runtime_ipc::ordered2::id(&self.offer)?;
        host.check_control_peer(&self.endpoint)
    }

    fn text(&self) -> Result<Zeroizing<String>> {
        let bytes = Zeroizing::new(serde_json::to_vec(self)?);
        Ok(Zeroizing::new(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(&bytes))))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    version: u8,
    claim: String,
    records: [Option<Entry>; 4],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    card: String,
    alias: String,
    slot: u8,
    ticket: Ticket,
    issuing: bool,
    peer: Option<EndpointAddr>,
    remote_offer: Option<Vec<u8>>,
    ceremony: Option<Ceremony>,
    last_import: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    version: u8,
    token: String,
    address: EndpointAddr,
    packet: Option<Packet>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    offer: Vec<u8>,
    approval: Option<Approval>,
    locators: Option<[String; 2]>,
}

fn ready<'a>(catalogue: &'a Value, card: &str) -> Option<&'a Value> {
    catalogue["scoped_pairs"].as_array()?.iter().find(|row| row["relationship"] == card && row["ready"] == true)
}

fn has_record(catalogue: &Value, card: &str) -> bool {
    catalogue["scoped_pairs"].as_array().is_some_and(|rows| rows.iter().any(|row| row["relationship"] == card))
}

impl Store {
    fn path(host: &Host) -> PathBuf {
        host.doc.home.join("scoped-contacts.sealed")
    }

    fn read(host: &Host) -> Result<Self> {
        Self::read_profile(&host.doc.home, &host.doc.public.claim)
    }

    fn read_profile(home: &Path, claim: &str) -> Result<Self> {
        let path = home.join("scoped-contacts.sealed");
        if !path.try_exists()? {
            return Ok(Self { version: 1, claim: claim.into(), records: Default::default() });
        }
        let raw = model::read(&path, STORE_CAP)?;
        let value: Self = serde_json::from_slice(&account_network::unprotect(&raw)?)?;
        ensure!(value.version == 1 && value.claim == claim, "Сохранённые приглашения принадлежат другому профилю");
        for (index, record) in value.records.iter().enumerate() {
            if let Some(record) = record {
                ensure!(usize::from(record.slot) == index, "Неверная позиция контакта");
                kilogram_runtime_ipc::ordered2::id(&record.card)?;
            }
        }
        Ok(value)
    }

    fn save(&self, host: &Host) -> Result<()> {
        let raw = Zeroizing::new(serde_json::to_vec(self)?);
        let sealed = account_network::protect(&raw)?;
        ensure!(sealed.len() <= STORE_CAP, "Превышен размер сохранённых приглашений");
        atomic(&Self::path(host), &sealed)
    }

    fn allocate(&mut self, catalogue: &Value, wall: u64) -> Result<u8> {
        let old = catalogue["pairs"].as_array().context("Каталог контактов")?.len();
        for record in &mut self.records {
            if record.as_ref().is_some_and(|row| row.ticket.expires <= wall && !has_record(catalogue, &row.card)) {
                *record = None;
            }
        }
        ensure!(!self.records.iter().flatten().any(|record| ready(catalogue, &record.card).is_none()),
            "Сначала завершите текущее приглашение");
        let reserved = catalogue["recovered_catalogue"]["contacts"].as_array();
        (old..self.records.len()).rev().find(|slot| self.records[*slot].is_none()
            && !reserved.is_some_and(|rows| rows.iter().any(|row| row["slot"].as_u64() == Some(*slot as u64))))
            .and_then(|slot| u8::try_from(slot).ok()).context("Все карточки контактов заняты")
    }
}

pub(crate) fn recovery_contact_labels(home: &Path, claim: &str) -> Result<[Option<([u8; 32], String)>; 4]> {
    let store = Store::read_profile(home, claim)?;
    let mut labels: [Option<([u8; 32], String)>; 4] = Default::default();
    for (index, record) in store.records.into_iter().enumerate() {
        if let Some(record) = record {
            labels[index] = Some((kilogram_runtime_ipc::ordered2::id(&record.card)?, record.alias));
        }
    }
    Ok(labels)
}

impl Entry {
    fn check_offer(&self, bytes: &[u8], wall: u64) -> Result<wire::ScopedPairOffer> {
        let offer = wire::ScopedPairOffer::decode(bytes)?;
        offer.verify(wall)?;
        ensure!(offer.terms().kind == wire::ScopedOfferKind::Fresh && offer.terms().expires == self.ticket.expires,
            "Ожидается новое контекстное приглашение");
        if !self.issuing {
            ensure!(artifact::hex(&offer.digest()?) == self.ticket.offer, "Отпечаток приглашения изменился");
        }
        Ok(offer)
    }

    fn view(&self, wall: u64) -> Result<ScopedInviteView> {
        let subject = self.ceremony.as_ref().and_then(|ceremony| ceremony.subject(wall).ok());
        let visited = self.remote_offer.as_ref().map(|bytes| self.check_offer(bytes, wall)).transpose().ok().flatten();
        Ok(ScopedInviteView {
            card: self.card.clone(), label: self.alias.clone(), issuing: self.issuing,
            expires: self.ticket.expires, expired: wall >= self.ticket.expires,
            can_copy: self.issuing && wall < self.ticket.expires,
            peer_ready: visited.is_some(), peer_name: visited.as_ref().and_then(|offer| offer.terms().displayed_name.clone()),
            peer: match &visited { Some(offer) => Some(artifact::hex(offer.verify(wall)?.floor().authority.as_bytes())), None => None },
            own: subject.map(|(_, own, _)| artifact::hex(&own)),
            intent: subject.map(|(intent, _, _)| artifact::hex(&intent)),
            offered: self.ticket.offer.clone(),
            waiting: self.ceremony.as_ref().is_some_and(Ceremony::local_approval),
        })
    }

    fn packet(&self, host: &Host, catalogue: &Value) -> Result<Option<Packet>> {
        let Some(local) = &self.ceremony else { return Ok(None); };
        let (offer, approval) = local.payload();
        let locators = ready(catalogue, &self.card).and_then(|row| export_locators(host, &self.card, row).ok());
        Ok(Some(Packet { offer, approval, locators }))
    }
}

pub(super) fn project(host: &Host, catalogue: &mut Value) -> Result<Option<ScopedLink>> {
    let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище приглашений занято"))?;
    let store = Store::read(host)?;
    let wall = consent::now()?;
    let mut pending = Vec::new();
    let mut link = None;
    for record in store.records.iter().flatten() {
        if let Some(row) = catalogue["scoped_pairs"].as_array_mut().and_then(|rows| rows.iter_mut().find(|row| row["relationship"] == record.card && row["ready"] == true)) {
            row["label"] = json!(record.alias);
        } else {
            let view = record.view(wall)?;
            if view.can_copy {
                ensure!(link.is_none(), "Найдено несколько незавершённых приглашений");
                link = Some(ScopedLink { card: record.card.clone(), offer: record.ticket.offer.clone(), text: record.ticket.text()? });
            }
            pending.push(view);
        }
    }
    catalogue["scoped_invites"] = json!(pending);
    Ok(link)
}

pub(super) fn start(host: &Host, alias: String, displayed_name: String, pasted: Option<Zeroizing<String>>) -> Result<()> {
    use crate::ordered_dialog::admin::random;
    host.ui.check_open()?;
    ensure!(host.scoped_enabled.load(Ordering::Acquire), "Контекстная идентичность недоступна");
    ensure!(!alias.trim().is_empty() && alias.len() <= 96 && !alias.chars().any(|ch| ch.is_control() || ch == '/'),
        "Введите локальное имя контакта");
    let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище приглашений занято"))?;
    let catalogue = host.catalogue()?;
    ensure!(!catalogue["pairs"].as_array().is_some_and(|rows| rows.iter().any(|row| row["label"] == alias)),
        "Уже есть карточка с таким именем");
    let mut store = Store::read(host)?;
    ensure!(!store.records.iter().flatten().any(|entry| entry.alias == alias), "Уже есть карточка с таким именем");
    let slot = store.allocate(&catalogue, consent::now()?)?;
    let card = random()?;
    let (issuing, ticket, peer, ceremony) = if let Some(pasted) = pasted {
        let ticket = Ticket::parse(&pasted, host)?;
        (false, ticket.clone(), Some(ticket.endpoint.clone()), None)
    } else {
        let endpoint = host.endpoint.lock().map_err(|_| anyhow::anyhow!("Сеть недоступна"))?.clone().context("Сеть ещё не запущена")?;
        let name = (!displayed_name.trim().is_empty()).then_some(displayed_name);
        let local = Ceremony::issue(host, card, slot, wire::ScopedOfferKind::Fresh, name, None)?;
        let offer = local.offer()?;
        let ticket = Ticket {
            version: 1, endpoint: endpoint.addr(), token: artifact::id()?, offer: artifact::hex(&offer.digest()?),
            expires: offer.terms().expires,
        };
        ticket.check(host)?;
        (true, ticket, None, Some(local))
    };
    store.records[usize::from(slot)] = Some(Entry { card: artifact::hex(&card), alias, slot, ticket, issuing, peer,
        remote_offer: None, ceremony, last_import: None });
    store.save(host)?;
    host.changes.notify_one();
    Ok(())
}

pub(super) fn confirm(host: &Host, card: &str, shown: &str, name: String) -> Result<()> {
    let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище приглашений занято"))?;
    let mut store = Store::read(host)?;
    let current = store.records.iter_mut().flatten().find(|entry| entry.card == card).context("Показанное приглашение изменилось")?;
    let wall = consent::now()?;
    let raw = current.remote_offer.as_deref().context("Сначала посмотрите отпечаток собеседника")?;
    let peer = current.check_offer(raw, wall)?;
    if current.ceremony.is_none() {
        ensure!(artifact::hex(&peer.digest()?) == shown, "Показанное приглашение изменилось");
        let name = (!name.trim().is_empty()).then_some(name);
        current.ceremony = Some(Ceremony::issue(host, kilogram_runtime_ipc::ordered2::id(card)?, current.slot,
            wire::ScopedOfferKind::Fresh, name, Some(&peer))?);
    } else {
        current.ceremony.as_mut().context("Показанное приглашение изменилось")?
            .confirm(host, kilogram_runtime_ipc::ordered2::id(shown)?)?;
    }
    store.save(host)?;
    host.changes.notify_one();
    Ok(())
}

fn apply(host: &Host, current: &mut Entry, message: Packet, catalogue: &Value, wall: u64) -> Result<bool> {
    let mut changed = false;
    // After Ready, reconnects refresh the signed locators only. An expired
    // invitation never authorizes selecting another peer or preparing again.
    if wall < current.ticket.expires {
        current.check_offer(&message.offer, wall)?;
        match &current.remote_offer {
            Some(raw) => ensure!(raw == &message.offer, "Контекстный отпечаток изменился"),
            None => { current.remote_offer = Some(message.offer.clone()); changed = true; }
        }
        if let Some(local) = current.ceremony.as_mut() {
            let offer_changed = local.set_peer(message.offer, wall)?;
            let approved = message.approval.map(|proof| local.accept_proof(proof, wall)).transpose()?.unwrap_or(false);
            changed |= offer_changed || approved;
        }
    } else {
        ensure!(current.remote_offer.as_ref() == Some(&message.offer), "Истёкшее предложение или другой собеседник");
    }
    if let Some(locators) = message.locators && let Some(row) = ready(catalogue, &current.card) {
        let digest = hash(serde_json::to_string(&locators)?.as_bytes());
        if current.last_import.as_ref() != Some(&digest) {
            host.client.blocking(json!({"op":"scoped-direct-locators","relationship":current.card,
                "scope":row["scope"],"locators":locators}))?;
            current.last_import = Some(digest);
            changed = true;
        }
    }
    Ok(changed)
}

fn export_locators(host: &Host, card: &str, row: &Value) -> Result<[String; 2]> {
    let contexts: [String; 2] = serde_json::from_value(row["contexts"].clone())?;
    let export = |context: String| -> Result<_> {
        let target = ContextRef3 { relationship: card.into(), context };
        let raw = host.client.blocking(json!({"op":"export-locator","target":target}))?;
        Ok(raw["raw"].as_str().context("Маршрут контекстной переписки")?.to_owned())
    };
    let [a, b] = contexts.map(export);
    Ok([a?, b?])
}

fn progress(host: &Host, current: &Entry, catalogue: &Value, wall: u64) -> Result<()> {
    if wall >= current.ticket.expires || ready(catalogue, &current.card).is_some() { return Ok(()); }
    if let Some(local) = current.ceremony.as_ref().filter(|local| local.ready_for_stage()) {
        let prepared = local.prepare(host, None)?;
        if !has_record(catalogue, &current.card) {
            prepared.stage(host, catalogue["generation"].as_u64().context("Ревизия каталога")?)?;
        }
        let current = host.catalogue()?;
        prepared.activate(host, current["generation"].as_u64().context("Ревизия каталога")?)?;
        host.changes.notify_one();
    }
    Ok(())
}

pub(super) fn destinations(host: &Host) -> Result<Vec<(String, EndpointAddr)>> {
    if !host.scoped_enabled.load(Ordering::Acquire) { return Ok(Vec::new()); }
    let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище приглашений занято"))?;
    let wall = consent::now()?;
    Ok(Store::read(host)?.records.into_iter().flatten()
        .filter(|row| !row.issuing && wall < row.ticket.expires)
        .filter_map(|row| Some((row.card, row.peer?))).collect())
}

pub(super) async fn serve(host: Arc<Host>, connection: &iroh::endpoint::Connection) -> Result<()> {
    let peer = connection.remote_id();
    let (mut output, mut input) = timeout(Duration::from_secs(10), connection.accept_bi()).await??;
    let request: Exchange = serde_json::from_slice(&read(&mut input).await?)?;
    ensure!(request.version == 1 && request.address.id == peer && request.address.addrs.len() <= 16, "Режим или адрес приглашения");
    host.check_control_peer(&request.address)?;
    let reply = tokio::task::spawn_blocking(move || -> Result<_> {
        host.ui.check_open()?;
        let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище приглашений занято"))?;
        let mut store = Store::read(&host)?;
        let current = store.records.iter_mut().flatten().find(|entry| same_token(&entry.ticket.token, &request.token))
            .context("Приглашение недоступно")?;
        let wall = consent::now()?;
        let catalogue = host.catalogue()?;
        ensure!(current.peer.as_ref().is_none_or(|address| address.id == peer)
            && (current.ticket.expires > wall || ready(&catalogue, &current.card).is_some()), "Приглашение больше недоступно");
        let mut changed = false;
        if let Some(packet) = request.packet {
            changed = apply(&host, current, packet, &catalogue, wall)?;
            if current.peer.as_ref() != Some(&request.address) {
                current.peer = Some(request.address);
                changed = true;
            }
        }
        if changed { store.save(&host)?; host.changes.notify_one(); }
        let current = store.records.iter().flatten().find(|entry| same_token(&entry.ticket.token, &request.token))
            .context("Приглашение изменилось")?;
        progress(&host, current, &catalogue, wall)?;
        current.packet(&host, &host.catalogue()?)
    }).await??;
    write(&mut output, &reply).await?;
    let _ = timeout(Duration::from_secs(1), output.stopped()).await;
    Ok(())
}

pub(super) async fn sync(host: Arc<Host>, endpoint: Endpoint, card: String, remote: EndpointAddr) -> Result<()> {
    let before = host.clone();
    let local_address = endpoint.addr();
    let selected = card.clone();
    let request = tokio::task::spawn_blocking(move || -> Result<_> {
        let _guard = before.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище приглашений занято"))?;
        let store = Store::read(&before)?;
        let current = store.records.iter().flatten().find(|entry| entry.card == selected).context("Приглашение изменилось")?;
        let catalogue = before.catalogue()?;
        if consent::now()? >= current.ticket.expires && ready(&catalogue, &current.card).is_none() {
            return Ok(None);
        }
        Ok(Some(Exchange { version: 1, token: current.ticket.token.clone(), address: local_address,
            packet: current.packet(&before, &catalogue)? }))
    }).await??;
    let Some(request) = request else { return Ok(()); };
    host.check_fixture_control_peer(&remote)?;
    let connection = timeout(Duration::from_secs(6), endpoint.connect(remote, ALPN)).await??;
    let _close = ControlConnection(connection.clone());
    control_route(&connection, host.policy, &host.ui, "scoped-invite").await?;
    let (mut output, mut input) = timeout(Duration::from_secs(10), connection.open_bi()).await??;
    write(&mut output, &request).await?;
    let response: Option<Packet> = serde_json::from_slice(&read(&mut input).await?)?;
    if let Some(packet) = response {
        tokio::task::spawn_blocking(move || -> Result<()> {
            let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище приглашений занято"))?;
            let mut store = Store::read(&host)?;
            let current = store.records.iter_mut().flatten().find(|entry| entry.card == card).context("Приглашение изменилось")?;
            let catalogue = host.catalogue()?;
            let wall = consent::now()?;
            let changed = apply(&host, current, packet, &catalogue, wall)?;
            if changed { store.save(&host)?; host.changes.notify_one(); }
            let current = store.records.iter().flatten().find(|entry| entry.card == card).context("Приглашение изменилось")?;
            progress(&host, current, &catalogue, wall)
        }).await??;
    }
    Ok(())
}

async fn read(stream: &mut iroh::endpoint::RecvStream) -> Result<Vec<u8>> {
    Ok(timeout(Duration::from_secs(10), stream.read_to_end(CONTROL_CAP)).await??)
}

async fn write(stream: &mut iroh::endpoint::SendStream, value: &impl Serialize) -> Result<()> {
    let bytes = Zeroizing::new(serde_json::to_vec(value)?);
    ensure!(bytes.len() <= CONTROL_CAP, "Scoped invitation exchange cap");
    timeout(Duration::from_secs(10), stream.write_all(&bytes)).await??;
    stream.finish()?;
    Ok(())
}
