//! Private rendezvous on the existing account endpoint. Its token and
//! messages authorize device preparation only. Direct uses its usual ALPN.
use super::*;
use crate::ordered_dialog::runtime2::owner_scoped::advance::{
    AdvanceApproval, AdvanceDraftBasis, AdvancePacketProof, AdvanceReady, AdvanceRound, CompletedPermission,
    PreparedAdvanceOffer, StagedAdvanceReady, advance_permission_end,
};
use crate::ordered_dialog::runtime2::{now, scoped_advance_held};
use kilogram_protocol::ordered_dialog_v2 as wire;

pub(super) const ALPN: &[u8] = b"kilogram/peer-scoped-advance/1";
const PREFIX: &str = "kilogram://scoped-device/";
const CONTROL_CAP: usize = 64 * 1024;
const STORE_CAP: usize = 256 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    version: u8,
    endpoint: EndpointAddr,
    token: String,
    offer: String,
    scope: String,
    expires: u64,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.token.zeroize();
    }
}

impl Ticket {
    fn parse(host: &Host, text: &str) -> Result<Self> {
        ensure!(text.len() <= 16 * 1024, "Размер ссылки смены устройства превышен");
        let raw = Zeroizing::new(URL_SAFE_NO_PAD.decode(text.strip_prefix(PREFIX).context("Ожидается ссылка смены устройства")?)?);
        let ticket: Self = serde_json::from_slice(&raw)?;
        ensure!(ticket.version == 1 && ticket.endpoint.addrs.len() <= 16
            && now()? < ticket.expires, "Срок или версия ссылки смены устройства");
        for id in [&ticket.token, &ticket.offer, &ticket.scope] { kilogram_runtime_ipc::ordered2::id(id)?; }
        check_address(&ticket.endpoint, host.doc.route.relay.as_deref().context("Маршрут аккаунта")?)?;
        Ok(ticket)
    }

    fn text(&self) -> Result<Zeroizing<String>> {
        let raw = Zeroizing::new(serde_json::to_vec(self)?);
        Ok(Zeroizing::new(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(&raw))))
    }
}

#[derive(Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
struct Packet {
    offer: Option<wire::ScopedPairOffer>,
    approval: Option<AdvanceApproval>,
    round: AdvanceRound,
    ready: Option<AdvanceReady>,
    locators: Option<[String; 2]>,
    received_locators: bool,
    #[serde(default)]
    epoch_applied: bool,
    #[serde(default)]
    expired_seen: bool,
}

impl Packet {
    fn digest(&self) -> Result<wire::Id> {
        Ok(wire::hash(b"kg:scoped-advance:packet-content/v1\0", &postcard::to_allocvec(self)?))
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    packet: Packet,
    proof: Option<AdvancePacketProof>,
}

#[derive(Serialize, Deserialize)]
struct Exchange {
    version: u8,
    token: String,
    address: EndpointAddr,
    envelope: Envelope,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    version: u8,
    claim: String,
    target: ContextRef3,
    issuer: bool,
    ticket: Ticket,
    peer: Option<EndpointAddr>,
    prepared: Option<PreparedAdvanceOffer>,
    former: Option<[String; 2]>,
    own: Packet,
    remote: Packet,
    protected: String,
    complete: bool,
    #[serde(default)]
    acknowledged: bool,
}

pub(super) struct Projection {
    pub target: ContextRef3,
    pub confirmation: Option<String>,
    pub former: Option<String>,
    pub successor: Option<String>,
    pub status: &'static str,
    pub can_start: bool,
    pub renew_permission: bool,
    pub link: Option<Zeroizing<String>>,
}

impl Entry {
    fn renews_permission(&self) -> bool {
        self.own.offer.as_ref().or(self.remote.offer.as_ref())
            .is_some_and(|offer| matches!(offer.terms().kind, wire::ScopedOfferKind::RenewPermission { .. }))
    }

    fn approved_pair(&self) -> Result<CompletedPermission> {
        Ok(CompletedPermission {
            counterpart: self.remote.offer.clone().context("Нет парного предложения")?,
            local: self.own.approval.clone().context("Нет своего подтверждения")?,
            remote: self.remote.approval.clone().context("Нет подтверждения собеседника")?,
        })
    }

    fn status(&self, host: &Host) -> Result<serde_json::Value> {
        let request = artifact::hex(&self.request()?);
        host.client.blocking(json!({"op":"scoped-advance-status","target":self.target,"request":request}))
    }

    /// Once the local final endorsement could have let the counterpart stage,
    /// keep this exact decision. A committed stage wins even if its IPC reply
    /// and the corresponding frontend save were interrupted.
    fn can_reconcile(&self, host: &Host) -> Result<bool> {
        if self.renews_permission() || self.peer.is_none() || self.remote.offer.is_none()
            || self.own.approval.is_none() || self.remote.approval.is_none()
        {
            return Ok(false);
        }
        Ok(self.own.ready.is_some() || !self.own.round.endorsements.authority.is_empty()
            || matches!(self.status(host)?["state"].as_str(), Some("staged" | "changed")))
    }

    fn can_exchange(&self, host: &Host, wall: u64) -> Result<bool> {
        Ok(wall < self.ticket.expires || self.can_reconcile(host)?)
    }

    fn can_start(&self, host: &Host, wall: u64) -> Result<bool> {
        Ok((self.complete && (self.renews_permission() || if self.issuer { self.remote_ack() } else { self.acknowledged }))
            || (wall >= self.ticket.expires && !self.can_reconcile(host)?))
    }

    fn remote_ack(&self) -> bool {
        self.remote.received_locators || (self.own.epoch_applied && self.remote.expired_seen)
    }

    fn local_ack(&self) -> bool {
        self.own.received_locators || self.own.expired_seen
    }

    fn path(host: &Host) -> PathBuf { host.doc.home.join("scoped-advance.sealed") }

    fn load(host: &Host) -> Result<Option<Self>> {
        let path = Self::path(host);
        if !path.try_exists()? { return Ok(None); }
        let raw = model::read(&path, STORE_CAP)?;
        let open = account_network::unprotect(&raw)?;
        let value: Self = serde_json::from_slice(&open)?;
        ensure!(value.version == 1 && value.claim == host.doc.public.claim,
            "Сохранённая смена устройства относится к другому профилю");
        Ok(Some(value))
    }

    fn save(&self, host: &Host) -> Result<()> {
        let raw = Zeroizing::new(serde_json::to_vec(self)?);
        let sealed = account_network::protect(&raw)?;
        ensure!(sealed.len() <= STORE_CAP, "Превышен размер сохранённой смены устройства");
        atomic(&Self::path(host), &sealed)
    }

    fn session(&self, wall: u64) -> Result<Option<(wire::ScopedPairIntent, wire::ScopedPairBinding)>> {
        self.own.offer.as_ref().zip(self.remote.offer.as_ref())
            .map(|(own, remote)| wire::ScopedPairIntent::capture([own, remote], wall)).transpose().map_err(Into::into)
    }

    fn request(&self) -> Result<[u8; 16]> {
        self.own.offer.as_ref().or(self.remote.offer.as_ref()).map(|offer| offer.terms().request)
            .context("Предложение смены устройства ещё недоступно")
    }

    fn ticket_digest(&self) -> Result<wire::Id> {
        let token = Zeroizing::new(kilogram_runtime_ipc::ordered2::id(&self.ticket.token)?);
        Ok(wire::hash(b"kg:scoped-advance:ticket/v1\0", &token[..]))
    }

    fn outgoing(&self, host: &Host, sender: EndpointId, recipient: EndpointId) -> Result<Envelope> {
        let proof = if let Some(offer) = &self.own.offer {
            let completed = (self.complete && self.renews_permission()).then(|| self.approved_pair()).transpose()?;
            let continuation = (now()? >= self.ticket.expires).then(|| self.approved_pair()).transpose()?;
            let value = host.client.blocking(json!({"op":"scoped-advance-packet","target":self.target,
                "offer":offer,"prepared":self.prepared,"completed":completed,"continuation":continuation,
                "ticket":artifact::hex(&self.ticket_digest()?),
                "sender":artifact::hex(sender.as_bytes()),"recipient":artifact::hex(recipient.as_bytes()),
                "content":artifact::hex(&self.own.digest()?)}))?;
            Some(serde_json::from_value(value)?)
        } else { None };
        Ok(Envelope { packet: self.own.clone(), proof })
    }

    fn check_available(host: &Host) -> Result<()> {
        host.ui.check_open()?;
        ensure!(host.scoped_enabled.load(Ordering::Acquire), "Контекстная идентичность недоступна");
        if let Some(entry) = Self::load(host)? {
            ensure!(entry.can_start(host, now()?)?,
                "Сначала завершите начатую смену устройства");
        }
        Ok(())
    }

    fn view(&self, host: &Host) -> Result<Projection> {
        let wall = now()?;
        let mut confirmation = None;
        let status = if self.complete && self.own.expired_seen { "renew-after-advance" }
            else if self.complete { "complete" }
            else if self.own.epoch_applied { "waiting-routes" }
            else if wall >= self.ticket.expires && self.can_reconcile(host)? { "reconciling" }
            else if wall >= self.ticket.expires { "expired" }
            else if self.own.ready.is_some() { "staged" }
            else if self.own.approval.is_some() { "preparing" }
            else if let Some((intent, _)) = self.session(wall)? {
                confirmation = Some(artifact::hex(&intent.digest()?));
                "confirm"
            } else if !self.issuer && self.remote.offer.is_some() {
                confirmation = Some(self.ticket.offer.clone());
                "confirm"
            } else { "waiting" };
        Ok(Projection {
            target: self.target.clone(), confirmation,
            former: self.former.as_ref().map(|devices| devices[0].clone()),
            successor: self.former.as_ref().map(|devices| devices[1].clone()), status,
            can_start: self.can_start(host, wall)?,
            renew_permission: self.renews_permission(),
            link: (self.issuer && wall < self.ticket.expires && !self.complete)
                .then(|| self.ticket.text()).transpose()?,
        })
    }

    fn accept(&mut self, host: &Host, envelope: Envelope, peer: EndpointAddr, recipient: EndpointId) -> Result<()> {
        ensure!(self.peer.as_ref().is_none_or(|old| old.id == peer.id), "Адрес смены устройства изменился");
        let mut packet = envelope.packet;
        let Some(offer) = packet.offer.as_ref() else {
            ensure!(packet == Packet::default() && envelope.proof.is_none() && now()? < self.ticket.expires,
                "Предложение смены устройства отсутствует");
            return Ok(());
        };
        let wall = now()?;
        let proof_wall = if wall >= self.ticket.expires {
            ensure!(self.remote.offer.as_ref() == Some(offer) && self.can_reconcile(host)?,
                "Срок нового предложения смены устройства истёк");
            self.ticket.expires.checked_sub(1).context("Срок смены устройства")?
        } else { wall };
        envelope.proof.context("Не подписан ответ о смене устройства")?
            .verify(offer, self.ticket_digest()?, *peer.id.as_bytes(), *recipient.as_bytes(), packet.digest()?, proof_wall)?;
        let offer = packet.offer.take().context("Предложение смены устройства отсутствует")?;
        ensure!(artifact::hex(&offer.terms().scope.id) == self.ticket.scope
            && offer.terms().expires == self.ticket.expires, "Другая смена устройства");
        let incoming = self.remote.offer.is_none();
        if let Some(stored) = &self.remote.offer { ensure!(stored == &offer, "Получено другое предложение смены устройства"); }
        if incoming {
            if self.issuer {
                let local = self.own.offer.as_ref().context("Предложение смены устройства отсутствует")?;
                wire::ScopedPairIntent::capture([local, &offer], wall)?;
            } else {
                ensure!(artifact::hex(&offer.digest()?) == self.ticket.offer, "Отпечаток ссылки изменился");
                let shown = host.client.blocking(json!({"op":"scoped-advance-inspect","target":self.target,"counterpart":offer}))?;
                self.former = Some(serde_json::from_value(shown["devices"].clone())?);
            }
            self.remote.offer = Some(offer);
        }
        self.peer = Some(peer);
        merge(&mut self.remote.approval, packet.approval)?;
        merge(&mut self.remote.ready, packet.ready)?;
        if let Some(locators) = packet.locators {
            merge_locators(&mut self.remote.locators, locators)?;
        }
        self.remote.received_locators |= packet.received_locators;
        self.remote.epoch_applied |= packet.epoch_applied;
        self.remote.expired_seen |= packet.expired_seen;
        for (old, new) in self.remote.round.lanes.iter_mut().zip(packet.round.lanes) {
            merge_bytes(&mut old.hello, new.hello)?;
            merge_bytes(&mut old.proof, new.proof)?;
            merge_bytes(&mut old.control, new.control)?;
        }
        let endorsements = &mut self.remote.round.endorsements;
        merge_bytes(&mut endorsements.authority, packet.round.endorsements.authority)?;
        merge_bytes(&mut endorsements.successor, packet.round.endorsements.successor)?;
        merge_bytes(&mut endorsements.peer, packet.round.endorsements.peer)?;
        Ok(())
    }

    fn progress(&mut self, host: &Host) -> Result<()> {
        if self.complete {
            if !self.remote_ack() && now()? < advance_permission_end(self.ticket.expires)? {
                self.refresh_locators(host, now()?)?;
                self.save(host)?;
            }
            return Ok(());
        }
        let Some(prepared) = self.prepared.clone() else { return Ok(()); };
        let Some((local, remote)) = self.own.approval.clone().zip(self.remote.approval.clone()) else { return Ok(()); };
        let changed = if self.renews_permission() {
            let counterpart = self.remote.offer.clone().context("Нет ответа на запрос разрешения")?;
            let approvals = if prepared.role == 0 { [local, remote] } else { [remote, local] };
            let draft = AdvanceDraftBasis { prepared, counterpart, approvals };
            let applied = host.client.blocking(json!({"op":"scoped-advance-renew-permission",
                "target":self.target,"draft":draft}))?;
            applied["state"] == "renewed"
        } else {
            self.progress_device(host, prepared, local, remote)?
        };
        if changed {
            self.own.epoch_applied = !self.renews_permission();
            if self.own.epoch_applied && (scoped_advance_held("before-locators")? || scoped_advance_held("after-activation-reply")?) {
                self.save(host)?;
                return Ok(());
            }
            if self.own.epoch_applied && now()? >= advance_permission_end(self.ticket.expires)? {
                if self.remote.epoch_applied && self.remote.ready.is_some() {
                    self.own.expired_seen = true;
                    self.finish();
                }
                self.save(host)?;
                return Ok(());
            }
            let wall = now()?;
            self.refresh_locators(host, wall)?;
            if let Some(locators) = &self.remote.locators && locators_current(Some(locators), wall)? {
                host.client.blocking(json!({"op":"scoped-direct-locators","relationship":self.target.relationship,
                    "scope":self.ticket.scope,"locators":locators}))?;
                self.own.received_locators = true;
                self.finish();
            }
            self.save(host)?;
        }
        Ok(())
    }

    fn refresh_locators(&mut self, host: &Host, wall: u64) -> Result<()> {
        if locators_current(self.own.locators.as_ref(), wall)? { return Ok(()); }
        let wires = self.own.offer.as_ref().context("Переписка не подготовлена")?.terms().wire;
        let locator = |context: wire::Id| -> Result<_> {
            let target = ContextRef3 { relationship: self.target.relationship.clone(), context: artifact::hex(&context) };
            let raw = host.client.blocking(json!({"op":"export-locator","target":target}))?;
            Ok(raw["raw"].as_str().context("Новый маршрут ещё недоступен")?.to_owned())
        };
        self.own.locators = Some([locator(wires[0])?, locator(wires[1])?]);
        Ok(())
    }

    fn finish(&mut self) {
        self.complete = true;
        self.protected.clear();
        self.prepared = None;
    }

    fn progress_device(&mut self, host: &Host, prepared: PreparedAdvanceOffer,
        local: AdvanceApproval, remote: AdvanceApproval,
    ) -> Result<bool> {
        let request = artifact::hex(&self.request()?);
        let current = self.status(host)?;
        let wall = now()?;
        let late = wall >= self.ticket.expires;
        if current["state"] == "absent" && (!late || self.remote.ready.is_some() && self.can_reconcile(host)?) {
            if unsettled_original(host, &self.target)? {
                return Ok(false);
            }
            let proof_wall = if late { self.ticket.expires.checked_sub(1).context("Срок смены устройства")? } else { wall };
            let (intent, _) = self.session(proof_wall)?.context("Подтверждена другая смена устройства")?;
            let own_endpoint = host.endpoint.lock().map_err(|_| anyhow::anyhow!("Маршрут аккаунта недоступен"))?
                .as_ref().context("Маршрут аккаунта недоступен")?.id();
            let peer = self.peer.as_ref().context("Собеседник ещё не подтверждён")?.id;
            let [own, remote_endpoint] = [*own_endpoint.as_bytes(), *peer.as_bytes()];
            let endpoints = if prepared.role == 0 { [own, remote_endpoint] } else { [remote_endpoint, own] };
            let token = kilogram_runtime_ipc::ordered2::id(&self.ticket.token)?;
            let binding = wire::hash(b"kg:peer-scoped-advance:transcript/v1\0",
                &[&token[..], &endpoints[0], &endpoints[1], &intent.digest()?].concat());
            let remote_offer = self.remote.offer.clone().context("Ответ на смену устройства отсутствует")?;
            let approvals = if prepared.role == 0 { [local, remote] } else { [remote, local] };
            let draft = AdvanceDraftBasis { prepared: prepared.clone(), counterpart: remote_offer, approvals };
            let result = host.client.blocking(json!({"op":"scoped-advance-round","target":self.target,"draft":draft,
                "endpoints":endpoints.map(|value| artifact::hex(&value)),"binding":artifact::hex(&binding),
                "locators":prepared.locators.map(|value| artifact::hex(&value)),"own":self.own.round,
                "remote":self.remote.round,"protected":self.protected,"continuation":self.remote.ready}))?;
            self.own.round = serde_json::from_value(result["own"].clone())?;
            self.protected = result["protected"].as_str().context("Подготовка смены устройства недоступна")?.to_owned();
            self.save(host)?;
        }
        let current = self.status(host)?;
        if current["state"] == "staged" && self.own.ready.is_none() {
            let value = host.client.blocking(json!({"op":"scoped-advance-ready","target":self.target,"request":request}))?;
            let ready: StagedAdvanceReady = serde_json::from_value(value)?;
            self.own.round.endorsements = ready.endorsements;
            self.own.ready = Some(ready.ready);
            self.save(host)?;
        }
        let changed = if current["state"] == "staged" && self.own.ready.is_some() && self.remote.ready.is_some() {
            if scoped_advance_held("before-activation")? { return Ok(false); }
            let result = host.client.blocking(json!({"op":"scoped-advance-finish","target":self.target,
                "request":request,"peer":self.remote.ready}))?;
            result["state"] == "changed"
        } else { current["state"] == "changed" };
        Ok(changed)
    }
}

fn unsettled_original(host: &Host, target: &ContextRef3) -> Result<bool> {
    let catalogue = host.catalogue()?;
    let contact = display::scoped_contacts(&catalogue)?.into_iter().find(|contact| {
        contact.relationship == target.relationship && contact.contexts[0] == target.context
    }).context("Контекстная переписка изменилась")?;
    host.with_scoped_messenger(&contact, |messenger| {
        messenger.refresh();
        Ok(messenger.projection().has_unsettled_original())
    })
}

fn merge<T: PartialEq>(current: &mut Option<T>, value: Option<T>) -> Result<()> {
    if let Some(value) = value {
        ensure!(current.as_ref().is_none_or(|known| known == &value), "Сохранённый ответ о смене устройства изменился");
        *current = Some(value);
    }
    Ok(())
}

fn merge_bytes(current: &mut Vec<u8>, value: Vec<u8>) -> Result<()> {
    if !value.is_empty() {
        ensure!(current.is_empty() || current == &value, "Сохранённая подготовка смены устройства изменилась");
        *current = value;
    }
    Ok(())
}

fn parse_locator(raw: &str) -> Result<wire::ParsedRuntimeLocator2> {
    Ok(wire::ParsedRuntimeLocator2::parse(&artifact::unhex(raw, 8192)?)?)
}

fn locators_current(locators: Option<&[String; 2]>, wall: u64) -> Result<bool> {
    let Some(locators) = locators else { return Ok(false); };
    for locator in locators {
        let locator = parse_locator(locator)?;
        let fields = locator.fields();
        if !(fields.not_before..fields.expires).contains(&wall) { return Ok(false); }
    }
    Ok(true)
}

fn merge_locators(current: &mut Option<[String; 2]>, incoming: [String; 2]) -> Result<()> {
    let Some(known) = current else {
        *current = Some(incoming);
        return Ok(());
    };
    for (old, new) in known.iter_mut().zip(incoming) {
        let previous = parse_locator(old)?.fields().revision;
        let revision = parse_locator(&new)?.fields().revision;
        if revision > previous {
            *old = new;
        } else if revision == previous {
            ensure!(*old == new, "Один номер маршрута соответствует разным данным");
        }
    }
    Ok(())
}

pub(super) fn project(host: &Host) -> Result<Option<Projection>> {
    if !host.scoped_enabled.load(Ordering::Acquire) { return Ok(None); }
    let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище подготовки устройства занято"))?;
    Entry::load(host)?.map(|entry| entry.view(host)).transpose()
}

pub(super) fn start(host: &Host, target: ContextRef3, pasted: Option<Zeroizing<String>>, renew_permission: bool) -> Result<()> {
    use crate::ordered_dialog::admin::random;
    let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище подготовки устройства занято"))?;
    Entry::check_available(host)?;
    let mut entry = if let Some(pasted) = pasted {
        let ticket = Ticket::parse(host, &pasted)?;
        let scope = host.client.blocking(json!({"op":"scoped-advance-scope","target":target}))?;
        ensure!(scope["scope"] == ticket.scope, "Ссылка относится к другой переписке");
        Entry { version: 1, claim: host.doc.public.claim.clone(), target, issuer: false,
            peer: Some(ticket.endpoint.clone()), ticket, prepared: None, former: None,
            own: Packet::default(), remote: Packet::default(), protected: String::new(), complete: false, acknowledged: false }
    } else {
        let endpoint = host.endpoint.lock().map_err(|_| anyhow::anyhow!("Маршрут аккаунта недоступен"))?
            .as_ref().context("Маршрут аккаунта недоступен")?.addr();
        let request = artifact::hex(&random::<16>()?);
        let value = host.client.blocking(json!({"op":"scoped-advance-offer","target":target,
            "request":request,"counterpart":null,"renew_permission":renew_permission}))?;
        let prepared: PreparedAdvanceOffer = serde_json::from_value(value)?;
        let offer = wire::ScopedPairOffer::decode(&prepared.offer)?;
        let ticket = Ticket { version: 1, endpoint, token: artifact::hex(&random::<32>()?),
            offer: artifact::hex(&offer.digest()?), scope: artifact::hex(&offer.terms().scope.id), expires: offer.terms().expires };
        let former = artifact::hex(&prepared.former_devices[usize::from(prepared.role)]);
        let current = artifact::hex(offer.verify(now()?)?.active_credential()?.0.device_id().as_bytes());
        Entry { version: 1, claim: host.doc.public.claim.clone(), target, issuer: true,
            ticket, peer: None, prepared: Some(prepared), former: Some([former, current]),
            own: Packet { offer: Some(offer), ..Default::default() }, remote: Packet::default(), protected: String::new(), complete: false,
            acknowledged: false }
    };
    entry.save(host)?;
    entry.progress(host)?;
    host.changes.notify_one();
    Ok(())
}

pub(super) fn confirm(host: &Host, target: ContextRef3, shown: &str) -> Result<()> {
    let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище подготовки устройства занято"))?;
    let mut entry = Entry::load(host)?.context("Смена устройства недоступна")?;
    ensure!(entry.target == target && entry.view(host)?.confirmation.as_deref() == Some(shown) && entry.own.approval.is_none(),
        "Показанная смена устройства изменилась");
    let remote = entry.remote.offer.clone().context("Предложение смены устройства недоступно")?;
    if entry.prepared.is_none() {
        let request = artifact::hex(&entry.request()?);
        let result = host.client.blocking(json!({"op":"scoped-advance-offer","target":target,"request":request,"counterpart":remote}))?;
        let prepared: PreparedAdvanceOffer = serde_json::from_value(result)?;
        entry.own.offer = Some(wire::ScopedPairOffer::decode(&prepared.offer)?);
        entry.prepared = Some(prepared);
    }
    let (intent, _) = entry.session(now()?)?.context("Смена устройства недоступна")?;
    let displayed = artifact::hex(&intent.digest()?);
    let value = host.client.blocking(json!({"op":"scoped-advance-approve","target":target,"prepared":entry.prepared,
        "counterpart":remote,"displayed":displayed}))?;
    entry.own.approval = Some(serde_json::from_value(value)?);
    entry.save(host)?;
    host.changes.notify_one();
    Ok(())
}

pub(super) fn destination(host: &Host) -> Result<Option<(String, EndpointAddr)>> {
    if !host.scoped_enabled.load(Ordering::Acquire) { return Ok(None); }
    let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище подготовки устройства занято"))?;
    let Some(entry) = Entry::load(host)? else { return Ok(None); };
    if entry.issuer || entry.complete && entry.acknowledged || !entry.can_exchange(host, now()?)? {
        return Ok(None);
    }
    Ok(entry.peer.map(|peer| (entry.ticket.offer.clone(), peer)))
}

pub(super) async fn serve(host: Arc<Host>, connection: &iroh::endpoint::Connection) -> Result<()> {
    let peer = connection.remote_id();
    let local = host.endpoint.lock().map_err(|_| anyhow::anyhow!("Маршрут аккаунта недоступен"))?
        .as_ref().context("Маршрут аккаунта недоступен")?.id();
    let (mut output, mut input) = timeout(Duration::from_secs(10), connection.accept_bi()).await??;
    let request: Exchange = read(&mut input).await?;
    ensure!(request.version == 1 && request.address.id == peer && request.address.addrs.len() <= 16,
        "Неверный адрес смены устройства");
    check_address(&request.address, host.doc.route.relay.as_deref().context("Маршрут аккаунта")?)?;
    let reply = tokio::task::spawn_blocking(move || -> Result<_> {
        let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище подготовки устройства занято"))?;
        let mut entry = Entry::load(&host)?.context("Ссылка смены устройства недоступна")?;
        ensure!(entry.issuer && same_token(&entry.ticket.token, &request.token) && entry.can_exchange(&host, now()?)?,
            "Ссылка смены устройства недоступна");
        entry.accept(&host, request.envelope, request.address, local)?;
        entry.save(&host)?;
        entry.progress(&host)?;
        host.changes.notify_one();
        ensure!(!entry.own.epoch_applied || !scoped_advance_held("after-activation-reply")?, "Controlled loss of successor reply");
        entry.outgoing(&host, local, peer)
    }).await??;
    write(&mut output, &reply).await?;
    let _ = timeout(Duration::from_secs(1), output.stopped()).await;
    Ok(())
}

pub(super) async fn sync(host: Arc<Host>, endpoint: Endpoint, offer: String, remote: EndpointAddr) -> Result<()> {
    let address = endpoint.addr();
    let local = address.id;
    let recipient = remote.id;
    let before = host.clone();
    let key = offer.clone();
    let request = tokio::task::spawn_blocking(move || -> Result<_> {
        let _guard = before.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище подготовки устройства занято"))?;
        let entry = Entry::load(&before)?.context("Предложение смены устройства недоступно")?;
        ensure!(!entry.issuer && entry.ticket.offer == key && entry.can_exchange(&before, now()?)?, "Предложение смены устройства изменилось");
        let envelope = entry.outgoing(&before, local, recipient)?;
        Ok(Exchange { version: 1, token: entry.ticket.token.clone(), address, envelope })
    }).await??;
    let link = timeout(Duration::from_secs(6), endpoint.connect(remote.clone(), ALPN)).await??;
    let acknowledged_locally = request.envelope.packet.received_locators || request.envelope.packet.expired_seen;
    let _close = ControlConnection(link.clone());
    control_route(&link, host.policy, &host.ui, "scoped-device-advance").await?;
    let (mut output, mut input) = timeout(Duration::from_secs(10), link.open_bi()).await??;
    write(&mut output, &request).await?;
    let reply: Envelope = read(&mut input).await?;
    tokio::task::spawn_blocking(move || -> Result<()> {
        let _guard = host.scoped_new.lock().map_err(|_| anyhow::anyhow!("Хранилище подготовки устройства занято"))?;
        let mut entry = Entry::load(&host)?.context("Предложение смены устройства недоступно")?;
        ensure!(entry.ticket.offer == offer, "Предложение смены устройства изменилось");
        entry.accept(&host, reply, remote, local)?;
        entry.save(&host)?;
        entry.progress(&host)?;
        if acknowledged_locally && entry.local_ack() && entry.remote_ack() {
            entry.acknowledged = true;
            entry.save(&host)?;
        }
        host.changes.notify_one();
        Ok(())
    }).await?
}

async fn read<T: serde::de::DeserializeOwned>(stream: &mut iroh::endpoint::RecvStream) -> Result<T> {
    let raw = timeout(Duration::from_secs(10), stream.read_to_end(CONTROL_CAP)).await??;
    let (message, rest) = postcard::take_from_bytes(&raw)?;
    ensure!(rest.is_empty(), "Байт после сообщения смены устройства");
    Ok(message)
}

async fn write<T: Serialize>(stream: &mut iroh::endpoint::SendStream, message: &T) -> Result<()> {
    let raw = Zeroizing::new(postcard::to_allocvec(message)?);
    ensure!(raw.len() <= CONTROL_CAP, "Превышен размер сообщения смены устройства");
    timeout(Duration::from_secs(10), stream.write_all(&raw)).await??;
    stream.finish()?;
    Ok(())
}
