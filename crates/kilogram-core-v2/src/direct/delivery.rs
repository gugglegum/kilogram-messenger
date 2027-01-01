use super::*;

#[cfg(test)]
mod accounting;

fn grant(scope: Id, transcript: Id, from: DeviceId, to: DeviceId) -> Result<Id> {
    digest(&("kg.direct.v2.mutual-consent.1", scope, transcript, from, to))
}

// One bounded retry schedule per pending receipt, read or handover probe.
// After three retries wait for actual activity. Only the durable outbox
// keeps retrying beyond this point.
#[derive(Clone, Copy, Default)]
pub(super) enum BoundedRetry {
    #[default]
    Ready,
    Waiting {
        attempt: u8,
        at: Instant,
    },
    Parked,
}

impl BoundedRetry {
    fn failed(self, now: Instant) -> Self {
        let attempt = match self {
            Self::Ready => 1,
            Self::Waiting { attempt, .. } if attempt < 3 => attempt + 1,
            _ => return Self::Parked,
        };
        Self::Waiting {
            attempt,
            at: now + Duration::from_secs(1 << (attempt - 1)),
        }
    }

    fn due(self, now: Instant, wake: &mut impl FnMut(Instant)) -> bool {
        match self {
            Self::Waiting { at, .. } if at > now => {
                wake(at);
                false
            }
            Self::Parked => false,
            _ => true,
        }
    }
}

// A read is a cumulative display hint from the authenticated peer, never
// a durable receipt. Keep one pending boundary, including the unsaved tail.
#[derive(Default)]
pub(super) struct ReadProgress {
    pub(super) replay_on: Option<usize>,
    local: Option<(u64, Id)>,
    pending: bool,
    retry: BoundedRetry,
    next: Option<Instant>,
    pub(super) remote: u64,
    pub(super) observations: Vec<sqlcipher::Observation>,
}

impl ReadProgress {
    pub(super) fn advance(&mut self, n: u64, event: Id) {
        if self.local.is_none_or(|(last, _)| n > last) {
            self.local = Some((n, event));
            self.replay();
        }
    }

    fn replay(&mut self) {
        self.replay_on = None;
        self.pending = self.local.is_some();
        self.retry = BoundedRetry::Ready;
    }

    fn due(&mut self, now: Instant, wake: &mut impl FnMut(Instant)) -> Option<(Flight, Action)> {
        let (through, event) = self.local?;
        if !self.pending || !self.retry.due(now, wake) {
            return None;
        }
        if let Some(at) = self.next
            && at > now
        {
            wake(at);
            return None;
        }
        self.pending = false;
        // First view is immediate. Merge subsequent scroll frames without polling.
        self.next = Some(now + Duration::from_millis(180));
        Some((Flight::Read, Action::Read { through, event }))
    }

    // Keep this projection bounded even during a very long session. Park
    // and finish normally drain it with the other local display state.
    fn observe(
        &mut self,
        db: &WindowsProfile,
        scope: Id,
        reading: bool,
        through: u64,
    ) -> Result<i64> {
        if !reading
            && let Some(previous) = self
                .observations
                .iter()
                .find(|m| !m.reading && m.through == through)
        {
            return Ok(previous.at);
        }
        if self.observations.len() >= 128 {
            db.save_observations(&[(scope, &self.observations)])?;
            self.observations.clear();
        }
        let at = i64::try_from(pair::now()?)?;
        let after = if reading {
            self.remote
        } else {
            through.checked_sub(1).context("zero sequence")?
        };
        self.observations.push(sqlcipher::Observation {
            reading,
            after,
            through,
            at,
        });
        Ok(at)
    }
}

impl Peer {
    pub(super) fn new(contact: Contact, active: bool, network: Network, debt: bool) -> Self {
        Self {
            contact,
            active,
            owner: None,
            signature: Vec::new(),
            verified: None,
            // A saved contact isn't an instruction to dial. Pairing and
            // a durable outbox resume even if the chat is never selected.
            hello: pool::startup(network, active, debt),
            probe: None,
            last_path_recovery: None,
            handover: None,
            stalled: None,
            flight: None,
            cancel: None,
            link: None,
            reverse: None,
            expedite: None,
            crossed: None,
            greeting: None,
            routes: routes::Routes::default(),
            retry: None,
            backoff: 0,
            skip: 0,
            retry_buffer: None,
            saved: None,
            receipt_retry: BoundedRetry::Ready,
            seen: None,
            read: ReadProgress::default(),
            typing: None,
            download: None,
            check_files: true,
        }
    }

    fn prepare_signature(&mut self, signer: &DeviceIdentity) -> Result<()> {
        if self.signature.is_empty() {
            self.signature = signer
                .sign(&grant(
                    self.contact.scope,
                    self.contact.transcript,
                    signer.device_id(),
                    self.contact.remote.device,
                )?)
                .to_vec();
        }
        Ok(())
    }

    fn supersede(&mut self) {
        self.crossed = None;
        self.stalled = None;
        self.flight = Some(Flight::Superseded);
        self.cancel = None;
    }

    // A restart greeting resets speculative receive progress at the other
    // end. Preserve its write and the dial, but let a checked contact open
    // the next stream without waiting for Ready. Never bypass consent.
    pub(super) fn prioritize_work(&mut self) {
        if matches!(self.flight, Some(Flight::Typing | Flight::Fetch)) {
            self.supersede();
        }
        // A delayed read response cannot hold a user send or a saved proof.
        if matches!(self.flight, Some(Flight::Read)) {
            self.supersede();
            self.read.replay();
        }
        self.probe = None;
        if let Some(tx) = self.expedite.take() {
            let _ = tx.send(transport::Greeting::Urgent);
        }
    }

    // The remote computer can move while our own network stays unchanged.
    // Only an actual transition to zero paths can arm this burst. A peer
    // that repeatedly accepts and closes must not drive a tight dial loop.
    pub(super) fn last_path_lost(&mut self) {
        let now = Instant::now();
        if self.active
            && self.verified.is_some()
            && !self.hello
            && matches!(self.flight, None | Some(Flight::Read))
            && self.probe.is_none()
            && self.saved.is_none()
            && self
                .owner
                .as_ref()
                .is_some_and(|d| matches!(d.debt(), Ok(0)))
            && self
                .last_path_recovery
                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(60))
        {
            phase("last_path_lost");
            self.link = None;
            self.reverse = None;
            self.greeting = None;
            self.last_path_recovery = Some(now);
            self.probe = Some(BoundedRetry::Ready.failed(now));
        }
    }

    fn authenticate(
        &mut self,
        db: &WindowsProfile,
        local: &DeviceIdentity,
        proof: Vec<u8>,
        events: &mut Vec<Event>,
    ) -> Result<()> {
        let c = self.contact;
        let first = self.verified.is_none();
        if self.verified.as_ref() != Some(&proof) {
            c.remote.device.verify(
                &grant(c.scope, c.transcript, c.remote.device, local.device_id())?,
                &proof,
            )?;
            self.verified = Some(proof);
        }
        self.prepare_signature(local)?;
        if !self.active {
            db.activate(local, c)?;
            self.active = true;
            events.push(Event::Paired {
                scope: encode(&c.scope),
                peer: c.remote.device.to_string(),
            });
        }
        if first && let Some((number, event)) = db.local_read(c.scope)? {
            self.read.advance(number, event);
        }
        Ok(())
    }

    pub(super) fn open(
        &mut self,
        db: &WindowsProfile,
        local: &DeviceIdentity,
    ) -> Result<&mut Dialog<Rows>> {
        ensure!(self.active, "awaiting mutual confirmation");
        if self.owner.is_none() {
            self.owner = Some(db.open_dialog(
                DeviceIdentity::from_secret_bytes(local.secret_bytes()),
                self.contact.remote.device,
                self.contact.scope,
            )?);
        }
        self.owner.as_mut().context("missing dialog")
    }

    pub(super) fn flushed(&mut self, before: u64, events: &mut Vec<Event>) -> Result<()> {
        let last = self
            .owner
            .as_ref()
            .context("missing dialog")?
            .frontier()?
            .number;
        if last > before {
            if let Some(owner) = self.owner.as_mut() {
                desktop::apply_seen(owner, &mut self.seen)?;
                owner.storage.arrivals.retain(|n, _| *n > last);
            }
            let first = self.saved.map_or(before + 1, |r| r.0);
            self.saved = Some((first, last));
            if matches!(self.receipt_retry, BoundedRetry::Parked) {
                self.receipt_retry = BoundedRetry::Ready;
            }
            self.prioritize_work();
            events.push(Event::Persisted {
                scope: encode(&self.contact.scope),
                through: last,
            });
        }
        Ok(())
    }

    fn incoming(
        &mut self,
        db: &WindowsProfile,
        signer: &DeviceIdentity,
        action: Action,
        events: &mut Vec<Event>,
    ) -> Result<Reply> {
        let scope = encode(&self.contact.scope);
        match action {
            Action::Typing(active) => {
                events.push(Event::Typing { scope, active });
                Ok(Reply::Ready)
            }
            Action::Fetch { token, part, .. } => {
                let part = db.file_part(self.contact.scope, token, true, part)?;
                Ok(part.map_or(Reply::Gap, Reply::Part))
            }
            Action::Hello => {
                // The receiver may have lost the entire volatile suffix.
                if self.greeting.take().is_some() {
                    self.link = None;
                }
                if matches!(self.flight, Some(Flight::Push(_))) {
                    self.supersede();
                }
                self.skip = 0;
                self.retry_buffer = None;
                self.retry = None;
                self.backoff = 0;
                self.receipt_retry = BoundedRetry::Ready;
                self.read.replay();
                Ok(Reply::Ready)
            }
            Action::Push(wire) => {
                let n = wire.number;
                let owner = self.open(db, signer)?;
                let saved = owner.frontier()?.number;
                let end = saved
                    .checked_add(owner.pending_count() as u64)
                    .context("inbox overflow")?;
                if n > end.saturating_add(1) {
                    return Ok(Reply::Gap);
                }
                let event = owner.receive(Instant::now(), wire)?;
                let mut ack = owner.receipt(n)?;
                if n > end {
                    let row = if owner.buffered(n)?.is_some() {
                        owner
                            .storage
                            .arrivals
                            .insert(n, i64::try_from(pair::now()?)?);
                        let row = owner.buffered(n)?.context("missing buffered message")?;
                        row.clone()
                    } else {
                        owner.row(false, n)?.0
                    };
                    if files::attachment(&row.text).is_some() {
                        owner.flush()?;
                        ack = owner.receipt(n)?;
                        self.check_files = true;
                    }
                    events.push(Event::Incoming {
                        scope,
                        item: Item::new((row, event)),
                    });
                }
                self.flushed(saved, events)?;
                Ok(ack.map_or(Reply::Buffered, Reply::Stored))
            }
            Action::Read { through, event } => {
                if through > self.read.remote {
                    db.check_peer_read(self.contact.scope, through, event)?;
                    let observed = self.read.observe(db, self.contact.scope, true, through)?;
                    self.read.remote = through;
                    events.push(Event::PeerRead {
                        scope,
                        through,
                        observed,
                    });
                }
                Ok(Reply::Ready)
            }
            Action::Saved(proof) => {
                let observed = i64::try_from(pair::now()?)?;
                let first = proof.bounds.first;
                let last = proof.bounds.last;
                let owner = self.open(db, signer)?;
                let old = owner.debt()?;
                owner.acknowledge_range(proof)?;
                if owner.debt()? < old {
                    events.push(Event::Delivered {
                        scope,
                        first,
                        last,
                        observed,
                    });
                }
                if owner.debt()? == 0 {
                    self.retry_buffer = None;
                    self.retry = None;
                }
                // A verified cumulative proof can overtake a delayed
                // Push response, even without a network change. Cancel
                // standby work and never publish Buffered after Delivered.
                if matches!(self.flight, Some(Flight::Push(n)) if first <= n && n <= last) {
                    self.supersede();
                    self.handover = None;
                    self.backoff = 0;
                    phase("receipt_overtook_push");
                }
                Ok(Reply::Ready)
            }
        }
    }

    fn restore_saved(&mut self, first: u64, last: u64) {
        // A flush while this proof was in flight may have extended the tail.
        self.saved = Some((first, self.saved.map_or(last, |(_, end)| end)));
    }

    fn fail(&mut self, flight: Flight, events: &mut Vec<Event>) -> Result<()> {
        if matches!(flight, Flight::Fetch) {
            self.transfer_failure(events);
        }
        let last = self.link.take().map(|c| c.stable_id());
        self.reverse = None;
        events.extend(self.routes.failed(self.contact.scope, last));
        if matches!(flight, Flight::Read) {
            self.read.pending = true;
            self.read.retry = self.read.retry.failed(Instant::now());
            return Ok(());
        }
        if let Flight::Saved(first, last) = flight {
            self.restore_saved(first, last);
            self.receipt_retry = self.receipt_retry.failed(Instant::now());
            phase("receipt_retained");
            // Do not delay an outgoing reply or replay a buffered Push.
            return Ok(());
        }
        self.skip = 0;
        self.retry_buffer = None;
        // A receipt notification may be lost. The sender retains the
        // ciphertext until a verifiable proof, including after a restart.
        let debt = self
            .owner
            .as_ref()
            .map(Dialog::debt)
            .transpose()?
            .unwrap_or(0);
        if let Flight::Probe(attempt) = flight
            && debt == 0
            && self.saved.is_none()
            && !self.routes.reachable()
            && self.probe.is_none()
        {
            // An interface can appear before its route is usable. An explicit
            // network refinement during this dial already queued a fresh probe.
            let next = attempt.failed(Instant::now());
            if !matches!(next, BoundedRetry::Parked) {
                phase("probe_retry");
                self.probe = Some(next);
            } else {
                phase("probe_parked");
                field::Trace::peer(&self.contact.scope).mark("probe_parked");
            }
        }
        if debt != 0 || (!self.active && self.backoff < 3) {
            self.retry = Some(Instant::now() + Duration::from_secs(1 << self.backoff.min(4)));
            self.backoff = self.backoff.saturating_add(1);
            if !self.active {
                self.hello = true;
            }
        }
        Ok(())
    }

    fn action(
        &mut self,
        receipt_due: bool,
        now: Instant,
        wake: &mut impl FnMut(Instant),
    ) -> Result<Option<(Flight, Action)>> {
        if self.hello {
            self.hello = false;
            return Ok(Some((Flight::Hello, Action::Hello)));
        }
        if let Some(attempt) = self.probe
            && attempt.due(now, wake)
        {
            self.probe = None;
            return Ok(Some((Flight::Probe(attempt), Action::Hello)));
        }
        let Some(owner) = self.owner.as_ref() else {
            return Ok(None);
        };
        if receipt_due && let Some((first, end)) = self.saved {
            let last = first.saturating_add(MAX_ITEMS as u64 - 1).min(end);
            let proof = owner.range_receipt(first, last)?;
            self.saved = if last < end {
                Some((last + 1, end))
            } else {
                None
            };
            return Ok(Some((Flight::Saved(first, last), Action::Saved(proof))));
        }
        if owner.debt()? == 0 {
            self.retry_buffer = None;
            return Ok(None);
        }
        let prefix = owner.storage.prefix();
        if self.skip < prefix.sent.number
            && let Some(n) = owner.storage.pending_after(self.skip, 1)?.first().copied()
        {
            let wire = owner.envelope(n)?.context("missing queued envelope")?;
            return Ok(Some((Flight::Push(n), Action::Push(wire))));
        }
        // Only a real outstanding, temporarily accepted batch owns this timer.
        self.retry_buffer
            .get_or_insert_with(|| Instant::now() + AGE + Duration::from_secs(10));
        Ok(None)
    }

    fn finish(
        &mut self,
        db: &WindowsProfile,
        flight: Flight,
        reply: Reply,
        events: &mut Vec<Event>,
    ) -> Result<()> {
        match (flight, reply) {
            (Flight::Typing, Reply::Ready) => {}
            (Flight::Fetch, Reply::Part(bytes)) => self.receive_part(db, bytes, events),
            (Flight::Fetch, _) => self.stop_download(events),
            (Flight::Hello | Flight::Probe(_) | Flight::Saved(..), Reply::Ready) => {}
            (Flight::Read, Reply::Ready) => self.read.retry = BoundedRetry::Ready,
            (Flight::Push(n), Reply::Stored(proof)) => {
                ensure!(proof.number == n, "unexpected proof");
                let observed = i64::try_from(pair::now()?)?;
                let owner = self.owner.as_mut().context("missing dialog")?;
                let count = owner.debt()?;
                owner.acknowledge(proof)?;
                if owner.debt()? < count {
                    events.push(Event::Delivered {
                        scope: encode(&self.contact.scope),
                        first: n,
                        last: n,
                        observed,
                    });
                }
            }
            (Flight::Push(n), Reply::Buffered) => {
                let observed = self.read.observe(db, self.contact.scope, false, n)?;
                self.skip = n;
                // The peer accepted this push in RAM. Only a verified Stored
                // proof can settle the outbox or emit Delivered.
                events.push(Event::Buffered {
                    scope: encode(&self.contact.scope),
                    number: n,
                    observed,
                });
                self.retry_buffer
                    .get_or_insert_with(|| Instant::now() + AGE + Duration::from_secs(10));
            }
            (Flight::Push(_), Reply::Gap) => {
                anyhow::bail!("receiver gap");
            }
            _ => anyhow::bail!("unexpected response"),
        }
        self.backoff = 0;
        self.retry = None;
        // A verified response gives us a live link for pending proofs.
        self.receipt_retry = BoundedRetry::Ready;
        Ok(())
    }
}

impl Node {
    pub(super) fn handle(
        &mut self,
        link: &Connection,
        p: Packet,
        events: &mut Vec<Event>,
    ) -> Result<Response> {
        let endpoint = *link.remote_id().as_bytes();
        match p {
            Packet::Join(p) => self.proposal(endpoint, p, events),
            Packet::Chat {
                scope,
                signature,
                action,
            } => {
                let peer = self.peers.get_mut(&scope).context("unknown contact")?;
                ensure!(
                    peer.contact.remote.endpoint == endpoint,
                    "wrong peer connection"
                );
                peer.authenticate(&self.database, &self.signer, signature, events)?;
                let hello = matches!(action, Action::Hello);
                let reply = peer.incoming(&self.database, &self.signer, action, events)?;
                if self.online {
                    events.extend(peer.routes.received(scope, link));
                    self.pool.touch(scope, Instant::now(), true);
                    peer.probe = None;
                    if hello
                        && link.side() == iroh::endpoint::Side::Server
                        && transport::matches_route(self.network, link, peer.contact.remote)
                    {
                        if field::enabled() {
                            let trace = field::Trace::peer(&scope);
                            trace.mark("hello_accepted");
                            if peer.return_path(self.network).is_some() {
                                trace.mark("return_available");
                            }
                        }
                        if peer.read.pending {
                            peer.read.replay_on = Some(link.stable_id());
                        }
                        if let Some(tx) = peer.crossed.take() {
                            let _ = tx.send(link.clone());
                        }
                    }
                }
                Ok(Response::Chat {
                    signature: peer.signature.clone(),
                    reply,
                })
            }
        }
    }

    // Return a scope only for a current authenticated chat reply. A primed
    // greeting, a cancelled job or an old epoch must never start a reader.
    pub(super) fn complete(
        &mut self,
        outcome: Outcome,
        events: &mut Vec<Event>,
    ) -> Result<Option<Id>> {
        let Some(id) = outcome.scope else {
            if matches!(self.pairing,Pairing::Joining(serial,_,_) if serial==outcome.serial) {
                let Pairing::Joining(_, join, _) =
                    std::mem::replace(&mut self.pairing, Pairing::Idle)
                else {
                    anyhow::bail!("invalid admission state")
                };
                if let Ok(transport::Completion::Reply((_, Response::Answer(answer)))) =
                    outcome.result
                    && let Ok(review) = join.finish(self.local.device, answer)
                {
                    events.push(review.event());
                    self.pairing = Pairing::Checking(review);
                } else {
                    events.push(Event::JoinFailed);
                }
            }
            return Ok(None);
        };
        // This includes results already queued when the interface changed.
        if outcome.serial != self.network_epoch {
            return Ok(None);
        }
        // A locally withdrawn provisional scope must never be recreated by a late proof.
        let Some(peer) = self.peers.get_mut(&id) else {
            return Ok(None);
        };
        peer.cancel = None;
        peer.crossed = None;
        peer.stalled = None;
        peer.expedite = None;
        let flight = peer.flight.take().context("missing request")?;
        if matches!(flight, Flight::Superseded) {
            return Ok(None);
        }
        use transport::Completion;
        // A selected chat must have the same bounded recovery on a failed
        // startup dial as after a handover. Never retry a protocol rejection.
        let retry_start = matches!(flight, Flight::Hello)
            && outcome.result.is_err()
            && peer.active
            && self.network.uses_relay()
            && self.selected.is_some_and(|(selected, _)| selected == id);
        if let Ok(Completion::Primed(conn, greeting)) = outcome.result {
            ensure!(peer.active && matches!(flight, Flight::Hello | Flight::Probe(_)));
            // No authenticated application response yet. Don't publish a
            // route, mark anything delivered, or discard a pending receipt.
            peer.link = Some(conn);
            self.pool.touch(id, Instant::now(), false);
            peer.greeting = Some(greeting);
            peer.probe = None;
            return Ok(None);
        }
        if !peer.active
            && matches!(
                outcome.result,
                Ok(Completion::Reply((_, Response::Refused)))
            )
        {
            // No consent on the other side yet. Their own confirmation or
            // next startup initiates a fresh exchange, without periodic polls.
            return Ok(None);
        }
        if let Ok(Completion::Reply((link, Response::Chat { signature, reply }))) = outcome.result
            && peer
                .authenticate(&self.database, &self.signer, signature, events)
                .is_ok()
            && peer.finish(&self.database, flight, reply, events).is_ok()
        {
            if link.side() == iroh::endpoint::Side::Server {
                peer.reverse = None;
            }
            events.extend(peer.routes.sent(id, &link));
            self.pool.touch(id, Instant::now(), false);
            peer.link = Some(link);
            peer.probe = None;
            peer.handover = None;
            Ok(Some(id))
        } else {
            phase("exchange_failed");
            let failed = if retry_start {
                Flight::Probe(BoundedRetry::Ready)
            } else {
                flight
            };
            peer.fail(failed, events)?;
            Ok(None)
        }
    }

    // At startup a Hello can already be awaiting a reply before the UI
    // requests its first page. Move the extra dial allowance with the view.
    pub(super) fn select_greeting(&mut self, id: Id, visible: bool) {
        self.pool.view_changed(id, Instant::now());
        if let Some(peer) = self.peers.get(&id)
            && let Some(tx) = &peer.expedite
            && matches!(peer.flight, Some(Flight::Hello | Flight::Probe(_)))
        {
            let _ = tx.send(transport::Greeting::for_view(visible));
        }
    }

    // Explicit user actions can wake a parked open chat without restarting
    // the endpoint or disturbing other chats, receipts or a working path.
    pub(super) fn wake_selected(&mut self) -> Result<()> {
        if self.online
            && self.network.uses_relay()
            && let Some((id, _)) = self.selected
            && let Some(peer) = self.peers.get_mut(&id)
            && peer.active
            && !peer.hello
            && !peer.routes.reachable()
            && peer.flight.is_none()
            && peer.saved.is_none()
            && peer
                .owner
                .as_ref()
                .map(Dialog::debt)
                .transpose()?
                .unwrap_or(0)
                == 0
        {
            if peer.verified.is_none() {
                peer.hello = true;
            } else {
                peer.probe = Some(BoundedRetry::Ready);
            }
        }
        Ok(())
    }

    // A refinement is not a disconnect. Keep live streams and outstanding
    // proofs, wake backed-off work, and fold hints during one open-chat
    // probe into one fallback. User work still preempts that fallback.
    pub(super) fn refine_network(&mut self) -> Result<()> {
        if !self.online {
            return Ok(());
        }
        for (&scope, peer) in &mut self.peers {
            if !peer.active {
                continue;
            }
            peer.receipt_retry = BoundedRetry::Ready;
            if peer.read.pending {
                peer.read.retry = BoundedRetry::Ready;
            }
            if peer.retry.take().is_some() {
                peer.backoff = 0;
            }
            if self.selected.is_some_and(|(id, _)| id == scope)
                && !peer.routes.reachable()
                && matches!(peer.flight, None | Some(Flight::Probe(_)))
                && !peer.hello
                && peer.saved.is_none()
                && peer
                    .owner
                    .as_ref()
                    .map(Dialog::debt)
                    .transpose()?
                    .unwrap_or(0)
                    == 0
            {
                peer.probe = Some(BoundedRetry::Ready);
            }
        }
        Ok(())
    }

    pub(super) fn network_changed(&mut self, online: bool, events: &mut Vec<Event>) -> Result<()> {
        let replaced = self.online && online;
        self.pool = pool::Pool::default();
        self.online = online;
        self.network_epoch = self
            .network_epoch
            .checked_add(1)
            .context("network epoch exhausted")?;
        for (&scope, peer) in &mut self.peers {
            peer.cancel = None;
            peer.crossed = None;
            peer.read.replay_on = None;
            peer.stalled = None;
            peer.expedite = None;
            peer.greeting = None;
            peer.probe = None;
            peer.handover = online.then(Instant::now);
            peer.typing = None;
            peer.last_path_recovery = None;
            peer.link = None;
            peer.reverse = None;
            let selected = self.selected.is_some_and(|(id, _)| id == scope);
            if peer.active && (selected || peer.routes.announced()) {
                let redial = replaced && selected;
                peer.routes.forget_order();
                events.extend(peer.routes.invalidate(scope, !online, redial));
            } else {
                peer.routes = routes::Routes::default();
            }
            peer.backoff = 0;
            peer.retry = None;
            peer.receipt_retry = BoundedRetry::Ready;
            peer.skip = 0;
            peer.retry_buffer = None;
            // Push is still in the durable outbox. Hello and Saved were
            // removed by action(), so put them back before rescheduling.
            if peer.read.pending || matches!(peer.flight, Some(Flight::Read)) {
                peer.read.replay();
            }
            match peer.flight.take() {
                Some(Flight::Saved(first, last)) => {
                    peer.restore_saved(first, last);
                }
                Some(Flight::Hello) => peer.hello = true,
                _ => {}
            }
            // Restore an idle open chat without probing every contact.
            // A pending message or receipt already authenticates its link.
            if online
                && !peer.hello
                && peer.active
                && self.selected.is_some_and(|(id, _)| id == scope)
                && peer.saved.is_none()
                && peer
                    .owner
                    .as_ref()
                    .map(Dialog::debt)
                    .transpose()?
                    .unwrap_or(0)
                    == 0
            {
                peer.probe = Some(BoundedRetry::Ready);
            }
        }
        Ok(())
    }

    pub(super) fn schedule(
        &mut self,
        ep: Option<&Endpoint>,
        jobs: &mut JoinSet<Outcome>,
        events: &mut Vec<Event>,
    ) -> Result<Option<Instant>> {
        let now = Instant::now();
        let mut next = self.retire_idle(now, events);
        let mut wake = |at| next = Some(next.map_or(at, |n: Instant| n.min(at)));
        let expires = match &self.pairing {
            Pairing::Idle => None,
            Pairing::Joining(_, j, _) => Some(j.expires),
            Pairing::Offering(i) => Some(i.expires()),
            Pairing::Checking(r) => Some(r.expires),
        };
        if let Some(expires) = expires {
            let left = expires.saturating_sub(pair::now()?);
            if left == 0 {
                self.pairing = Pairing::Idle;
                events.push(Event::Expired);
            } else {
                wake(now + Duration::from_secs(left));
            }
        }
        for (&scope, peer) in &mut self.peers {
            // A deferred handover retry belongs only to the open chat.
            if self.selected.is_none_or(|(id, _)| id != scope) {
                peer.probe = None;
            }
            if let Some(owner) = peer.owner.as_mut()
                && let Some(deadline) = owner.deadline()
            {
                if now >= deadline {
                    let old = owner.frontier()?.number;
                    owner.advance(now)?;
                    peer.flushed(old, events)?;
                } else {
                    wake(deadline);
                }
            }
            let Some(ep) = ep else { continue };
            if !self.online
                || !self
                    .network
                    .allows(peer.contact.remote.ip, peer.contact.remote.port)
            {
                continue;
            }
            if peer.flight.is_some() {
                continue;
            }
            if peer.resume_file(&self.database).is_err() {
                events.push(Event::FileFailed {
                    scope: encode(&scope),
                });
            }
            let receipt_due = peer.saved.is_some() && peer.receipt_retry.due(now, &mut wake);
            if let Some(at) = peer.retry {
                if at > now {
                    wake(at);
                    if !receipt_due {
                        continue;
                    }
                } else {
                    peer.retry = None;
                }
            }
            if peer.retry_buffer.is_some_and(|at| at <= now) {
                peer.skip = 0;
                peer.retry_buffer = None;
            }
            if pool::can_start(
                self.network,
                jobs.len(),
                self.selected.is_some_and(|(id, _)| id == scope),
            ) && let Some((flight, action)) = peer
                .action(receipt_due, now, &mut wake)?
                .or_else(|| {
                    if peer.active && peer.verified.is_some() {
                        peer.read.due(now, &mut wake)
                    } else {
                        None
                    }
                })
                .or_else(|| peer.extra_work(now, &mut wake))
            {
                phase(match flight {
                    Flight::Typing => "typing",
                    Flight::Fetch => "file",
                    Flight::Read => "read",
                    Flight::Probe(_) => "probe",
                    Flight::Hello => "hello",
                    Flight::Saved(..) => "receipt",
                    Flight::Push(..) => "message",
                    Flight::Superseded => "superseded",
                });
                peer.flight = Some(flight);
                peer.prepare_signature(&self.signer)?;
                if peer.active {
                    events.extend(peer.routes.starting(scope));
                }
                let packet = Packet::Chat {
                    scope,
                    signature: peer.signature.clone(),
                    action,
                };
                let route = peer.contact.remote;
                let ep = ep.clone();
                let link = peer.for_send(self.local.endpoint, self.network);
                if matches!(flight, Flight::Read) {
                    peer.read.replay_on = None;
                }
                peer.link = link.clone();
                let network = self.network;
                let (cancel, cancelled) = tokio::sync::oneshot::channel();
                peer.cancel = Some(cancel);
                let greeting = peer.greeting.take();
                let priority = if peer.active && matches!(flight, Flight::Hello | Flight::Probe(_))
                {
                    // A retry is still interactive while the same chat is
                    // visible. The existing limit on attempts still applies.
                    let visible = self.selected.is_some_and(|(id, _)| id == scope);
                    let (tx, rx) =
                        tokio::sync::watch::channel(transport::Greeting::for_view(visible));
                    peer.expedite = Some(tx);
                    // A restart may already have durable work before the
                    // command port opens, including a send queued offline.
                    if peer.saved.is_some()
                        || peer
                            .owner
                            .as_ref()
                            .map(Dialog::debt)
                            .transpose()?
                            .unwrap_or(0)
                            > 0
                    {
                        peer.prioritize_work();
                    }
                    Some(rx)
                } else {
                    None
                };
                let serial = self.network_epoch;
                let handover = peer
                    .handover
                    .is_some_and(|at| at.elapsed() < transport::WAIT);
                let stalled = if matches!(flight, Flight::Push(_)) && network.uses_relay() {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    peer.stalled = Some(rx);
                    Some(transport::Standby {
                        notify: tx,
                        incoming: peer.return_path(network),
                        awaiting_hello: greeting.is_some(),
                    })
                } else {
                    None
                };
                let recent =
                    if link.is_none() && peer.active && peer.verified.is_some() && !handover {
                        peer.routes.take_recent(network, route.endpoint)
                    } else {
                        None
                    };
                let crossed =
                    if matches!(flight, Flight::Probe(_)) && peer.active && network.uses_relay() {
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        peer.crossed = Some(tx);
                        Some(rx)
                    } else {
                        None
                    };
                let signals = transport::Signals {
                    fresh: link.as_ref().and_then(|c| peer.routes.fresh_for(c)),
                    crossed,
                    priority,
                    stalled,
                    recent,
                };
                jobs.spawn(async move {
                    // Hold the tiny, unused greeting response through the
                    // next exchange, so dropping a stream cannot reset it
                    // underneath the peer while it is still replying.
                    let _greeting = greeting;
                    let result = tokio::select! {
                        biased;
                        _ = cancelled => Err(anyhow::anyhow!("exchange superseded")),
                        result = transport::attempt(ep, network, route, link, packet, handover, signals) => result,
                    };
                    Outcome {
                        scope: Some(scope),
                        serial,
                        result,
                    }
                });
            }
            if let Some(at) = peer.retry_buffer {
                wake(at);
            }
        }
        Ok(next)
    }
}

impl Node {
    #[cfg(all(test, feature = "direct-tests"))]
    pub(super) async fn shutdown(
        &mut self,
        endpoint: Option<&Endpoint>,
        finish: bool,
    ) -> Result<()> {
        self.shutdown_with_progress(endpoint, finish, || Ok(()))
            .await
    }

    // All local flushes take precedence over a best-effort network courtesy.
    // The sender still owns its encrypted outbox until it verifies the proof.
    pub(super) async fn shutdown_with_progress(
        &mut self,
        endpoint: Option<&Endpoint>,
        finish: bool,
        on_saved: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let mut result = Ok(());
        let mut jobs = JoinSet::new();
        for (&scope, peer) in &mut self.peers {
            let link = peer.for_send(self.local.endpoint, self.network);
            let Some(owner) = peer.owner.as_mut() else {
                continue;
            };
            let before = owner.frontier();
            if let Err(e) = owner
                .flush()
                .and_then(|_| desktop::apply_seen(owner, &mut peer.seen))
                .and_then(|_| owner.shutdown())
            {
                result = Err(e);
                continue;
            }
            let Some(endpoint) = endpoint else { continue };
            if !finish
                || !self.online
                || !self
                    .network
                    .allows(peer.contact.remote.ip, peer.contact.remote.port)
                || peer.verified.is_none()
                || jobs.len() >= 12
            {
                continue;
            }
            // Finish may arrive during the scroll-coalescing interval. Share
            // the existing bounded close window and never delay local saving.
            if jobs.len() < 11
                && (peer.read.pending || matches!(peer.flight, Some(Flight::Read)))
                && let Some((through, event)) = peer.read.local
                && let Some(link) = link.clone()
            {
                let packet = Packet::Chat {
                    scope,
                    signature: peer.signature.clone(),
                    action: Action::Read { through, event },
                };
                let ep = endpoint.clone();
                let network = self.network;
                let route = peer.contact.remote;
                jobs.spawn(async move {
                    let _ =
                        transport::exchange(ep, network, route, Some(link), packet, false).await;
                });
            }
            let (Ok(before), Ok(saved)) = (before, owner.frontier()) else {
                continue;
            };
            let first = match peer.flight {
                Some(Flight::Saved(start, _)) => start,
                _ => peer
                    .saved
                    .map(|range| range.0)
                    .unwrap_or(before.number.saturating_add(1)),
            };
            let last = saved.number;
            if first > last || last == 0 {
                continue;
            }
            // A longer outstanding range is repaired by normal outbox replay.
            let first = first.max(last.saturating_sub(MAX_ITEMS as u64 - 1));
            let Ok(proof) = owner.range_receipt(first, last) else {
                continue;
            };
            let packet = Packet::Chat {
                scope,
                signature: peer.signature.clone(),
                action: Action::Saved(proof),
            };
            let ep = endpoint.clone();
            let network = self.network;
            let route = peer.contact.remote;
            jobs.spawn(async move {
                let _ = transport::exchange(ep, network, route, link, packet, false).await;
            });
        }
        let reads: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, peer)| !peer.read.observations.is_empty())
            .map(|(&scope, peer)| (scope, peer.read.observations.as_slice()))
            .collect();
        if let Err(e) = self.database.save_observations(&reads) {
            result = Err(e);
        }
        // Even a disconnected GUI must not interrupt the orderly network shutdown.
        if finish && result.is_ok() {
            result = on_saved();
        }
        phase(if jobs.is_empty() {
            "close_no_receipts"
        } else {
            "close_wait_receipts"
        });
        let waited = tokio::time::timeout(Duration::from_millis(1200), async {
            while jobs.join_next().await.is_some() {}
        })
        .await;
        if waited.is_err() {
            phase("close_receipt_timeout");
        }
        jobs.shutdown().await;
        result
    }
}
