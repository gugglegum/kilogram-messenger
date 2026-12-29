use super::*;

impl Node {
    fn check_new(&self, remote: Route) -> Result<()> {
        ensure!(
            self.network.allows(remote.ip, remote.port) && remote.endpoint != self.local.endpoint,
            "address not permitted"
        );
        ensure!(
            !self
                .peers
                .values()
                .any(|p| p.contact.remote.device == remote.device
                    || p.contact.remote.endpoint == remote.endpoint),
            "already known"
        );
        Ok(())
    }

    // A view change invalidates the previous render target, including A-B-A.
    // Presenting the item only enables a later explicit Read command.
    pub(super) fn expose(&mut self, scope: &str, item: &Item) {
        if self.selected.is_some_and(|(id, _)| encode(&id) == scope)
            && self.exposed.as_ref().is_none_or(|(n, _)| *n < item.number)
        {
            self.exposed = Some((item.number, item.event_id.clone()));
        }
    }

    fn controls_page(&mut self) -> Result<Event> {
        let mut chats = Vec::new();
        for card in self.cards.as_mut().context("start list first")?.page(32)? {
            chats.push(Summary {
                scope: encode(&card.scope),
                peer: card.peer.to_string(),
                incoming: card.incoming.number,
                outgoing: card.outgoing.number,
                unread: card.unread().context("stale projection")?,
                debt: card.outstanding,
            });
        }
        Ok(Event::Chats { chats })
    }

    pub(super) fn selected(&mut self, scope: &str, view: u64) -> Result<&mut Dialog<Rows>> {
        let id = parse(scope)?;
        ensure!(self.selected == Some((id, view)), "inactive view");
        self.dialog(id)
    }

    fn dialog(&mut self, scope: Id) -> Result<&mut Dialog<Rows>> {
        let peer = self.peers.get_mut(&scope).context("unknown contact")?;
        peer.open(&self.database, &self.signer)
    }

    pub(super) fn control(
        &mut self,
        command: Command,
        desktop: bool,
        ep: Option<&Endpoint>,
        jobs: &mut JoinSet<Outcome>,
        events: &mut Vec<Event>,
    ) -> Result<Event> {
        let quick = matches!(command, Command::QuickReply { .. });
        let command = match command {
            Command::QuickReply {
                scope,
                request,
                text,
            } => {
                ensure!(desktop, "requires desktop");
                Command::Send {
                    scope,
                    view: 0,
                    request,
                    text,
                }
            }
            cmd => cmd,
        };
        let upload = matches!(command, Command::SendFile { .. });
        match command {
            Command::Typing {
                scope,
                view,
                active,
            } => {
                let id = self.selected(&scope, view)?.scope();
                let peer = self.peers.get_mut(&id).context("no peer")?;
                if peer.routes.reachable() {
                    peer.typing = Some((active, Instant::now()));
                }
                Ok(Event::Updated)
            }
            Command::GetFile {
                inspect,
                destination,
                scope,
                view,
                outgoing,
                number,
            } => self.get_file(scope, view, outgoing, number, destination, inspect),
            Command::GetProfile => Ok(Event::Profile {
                profile: self.database.presentation()?,
            }),
            Command::SetProfile {
                name,
                about,
                avatar,
            } => {
                let profile = Presentation {
                    name: name.trim().into(),
                    about: about.trim().into(),
                    avatar,
                };
                self.database.save_presentation(&profile)?;
                Ok(Event::Profile { profile })
            }
            Command::Invite => {
                ensure!(matches!(self.pairing, Pairing::Idle), "pairing in progress");
                ensure!(
                    self.network.name() != "offline",
                    "no suitable local network"
                );
                let (mut invite, ticket) = pair::Invitation::issue(self.local, &self.signer)?;
                invite.profile = self.database.presentation()?;
                let expires = invite.expires();
                self.pairing = Pairing::Offering(invite);
                Ok(Event::Invitation { ticket, expires })
            }
            Command::Join { ticket } => {
                let ep = ep.context("network unavailable")?;
                ensure!(matches!(self.pairing, Pairing::Idle), "pairing in progress");
                ensure!(jobs.len() < 16, "busy");
                let (join, route, p) = pair::Joining::introduce(
                    self.local,
                    &self.signer,
                    &ticket,
                    self.database.presentation()?,
                )?;
                self.check_new(route)?;
                let serial = self.serial()?;
                let (response, sender, reverse) = if self.network.nearby_active() {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    (Some(p.response()?), Some(tx), Some(rx))
                } else {
                    (None, None, None)
                };
                self.pairing = Pairing::Joining(serial, join, sender);
                let ep = ep.clone();
                let network = self.network;
                jobs.spawn(async move {
                    Outcome {
                        scope: None,
                        serial,
                        result: transport::join(ep, network, route, p, reverse)
                            .await
                            .map(transport::Completion::Reply),
                    }
                });
                Ok(Event::Joining { response })
            }
            Command::ConnectBack { response } => {
                ensure!(self.network.nearby_active(), "local network required");
                let Pairing::Offering(invite) = &self.pairing else {
                    anyhow::bail!("no invitation")
                };
                let (route, challenge) = invite.return_route(self.local.device, &response)?;
                self.check_new(route)?;
                if let Pairing::Offering(invite) = &mut self.pairing {
                    invite.expect_return(challenge);
                    self.connect_back = Some((route, challenge));
                }
                Ok(Event::Updated)
            }
            Command::Cancel => {
                ensure!(!matches!(self.pairing, Pairing::Idle), "no pairing");
                self.pairing = Pairing::Idle;
                Ok(Event::Cancelled)
            }
            Command::Confirm { code, name } => {
                let Pairing::Checking(review) = &self.pairing else {
                    anyhow::bail!("no comparison")
                };
                ensure!(
                    review.code() == code && pair::now()? < review.expires,
                    "wrong or expired comparison"
                );
                let c = review.contact;
                self.check_new(c.remote)?;
                let peer = Peer::new(c, false, self.network, false);
                let name = name.trim();
                ensure!(
                    name.chars().count() <= 48 && !name.chars().any(char::is_control),
                    "invalid alias"
                );
                self.database
                    .stage(c, &review.session, name, &review.profile)?;
                self.peers.insert(c.scope, peer);
                self.pairing = Pairing::Idle;
                Ok(Event::Confirmed {
                    scope: encode(&c.scope),
                })
            }
            Command::Waiting => Ok(Event::Waiting {
                pending: self
                    .peers
                    .values()
                    .filter(|p| !p.active)
                    .map(|p| {
                        (
                            encode(&p.contact.scope),
                            p.contact.remote.device.to_string(),
                        )
                    })
                    .collect(),
            }),
            Command::ForgetPending { scope } => {
                let id = parse(&scope)?;
                self.database.forget_pending(id)?;
                self.peers.remove(&id);
                Ok(Event::Cancelled)
            }
            Command::List => {
                self.cards = Some(self.database.snapshot()?);
                self.controls_page()
            }
            Command::More => self.controls_page(),
            Command::Select { scope } => {
                let id = parse(&scope)?;
                let chat = self.dialog(id)?;
                let buffered: Vec<Item> = chat
                    .pending
                    .iter()
                    .map(|p| Ok(Item::new((p.original.row.clone(), digest(&p.original)?))))
                    .collect::<Result<_>>()?;
                let draft = self.database.draft(id)?;
                let view = self.serial()?;
                if let Some((old, _)) = self.selected.replace((id, view)) {
                    self.select_greeting(old, false);
                }
                self.select_greeting(id, true);
                self.wake_selected()?;
                self.exposed = None;
                self.shown.clear();
                if let Some(item) = buffered.last() {
                    self.expose(&scope, item);
                }
                Ok(Event::Selected {
                    view,
                    scope,
                    draft,
                    buffered,
                })
            }
            Command::LeaveView { view } => {
                ensure!(
                    self.selected.is_some_and(|(_, token)| token == view),
                    "inactive view"
                );
                if let Some((old, _)) = self.selected.take() {
                    self.select_greeting(old, false);
                }
                self.exposed = None;
                self.shown.clear();
                Ok(Event::Updated)
            }
            Command::History {
                view,
                scope,
                outgoing,
                before,
                limit,
                query,
            } => {
                ensure!(limit <= 64, "limit too large");
                let query = query.unwrap_or_default().to_lowercase();
                ensure!(query.len() <= 1024, "query too long");
                let rows = self
                    .selected(&scope, view)?
                    .history_before(outgoing, before, limit)?;
                // Advance even when this particular page has no matches.
                let before = rows.first().map(|p| p.0.number).filter(|n| *n > 1);
                let items: Vec<Item> = rows
                    .into_iter()
                    .filter(|(row, _)| query.is_empty() || row.text.to_lowercase().contains(&query))
                    .map(Item::new)
                    .collect();
                if !outgoing
                    && query.is_empty()
                    && let Some(item) = items.last()
                {
                    self.expose(&scope, item);
                }
                Ok(Event::History {
                    view,
                    scope,
                    outgoing,
                    items,
                    before,
                })
            }
            Command::Draft { scope, view, text } => {
                let id = self.selected(&scope, view)?.scope();
                self.database.save_draft(id, &text)?;
                Ok(Event::Updated)
            }
            Command::Read {
                view,
                scope,
                number,
                event_id,
            } => {
                ensure!(
                    self.exposed.as_ref() == Some(&(number, event_id.clone())),
                    "message not shown in current view"
                );
                let owner = self.selected(&scope, view)?;
                let saved = owner.frontier()?.number;
                ensure!(
                    saved.checked_add(owner.pending_count() as u64) == Some(number),
                    "stale read boundary"
                );
                let id = owner.scope();
                owner.flush()?;
                let result = owner.mark_read(Frontier {
                    number,
                    event: Some(parse(&event_id)?),
                });
                self.peers
                    .get_mut(&id)
                    .context("no peer")?
                    .flushed(saved, events)?;
                result?;
                if let Some(peer) = self.peers.get_mut(&id) {
                    peer.seen = None;
                    peer.read.advance(number, parse(&event_id)?);
                }
                Ok(Event::Updated)
            }
            Command::SendFile {
                view,
                scope,
                request,
                path: text,
            }
            | Command::Send {
                view,
                scope,
                request,
                text,
            } => {
                let id = parse(&scope)?;
                let key = parse(&request)?;
                let owner = if quick {
                    self.dialog(id)?
                } else {
                    self.selected(&scope, view)?
                };
                ensure!(
                    !desktop || !text.contains("\u{1f}kg-file-1 "),
                    "reserved file marker"
                );
                let before = owner.frontier()?.number;
                let text = if upload {
                    let (offer, token, data) = files::prepare(&text)?;
                    owner.storage.upload = Some((token, data));
                    offer
                } else {
                    text
                };
                owner.storage.clear_draft = desktop && !upload && !quick;
                let result = owner.send(key, text);
                owner.storage.upload = None;
                owner.storage.clear_draft = false;
                result?;
                let sent = sent(owner, scope, request, key)?;
                let peer = self.peers.get_mut(&id).context("no peer")?;
                peer.flushed(before, events)?;
                if matches!(
                    sent,
                    Event::Sent {
                        delivered: false,
                        ..
                    }
                ) {
                    peer.prioritize_work();
                }
                Ok(sent)
            }
            Command::Status { scope, request } => {
                let key = parse(&request)?;
                sent(self.dialog(parse(&scope)?)?, scope, request, key)
            }
            Command::Flush { scope } => {
                let id = parse(&scope)?;
                let chat = self.dialog(id)?;
                let before = chat.frontier()?.number;
                chat.flush()?;
                self.peers
                    .get_mut(&id)
                    .context("no peer")?
                    .flushed(before, events)?;
                Ok(Event::Updated)
            }
            other => self.desktop(other, events),
        }
    }

    pub(super) fn proposal(
        &mut self,
        endpoint: Id,
        p: pair::Proposal,
        events: &mut Vec<Event>,
    ) -> Result<Response> {
        self.check_new(p.route())?;
        let Pairing::Offering(invite) = &mut self.pairing else {
            anyhow::bail!("no open invitation")
        };
        let (review, answer) = invite.receive(&self.signer, endpoint, p)?;
        self.pairing = Pairing::Idle;
        events.push(review.event());
        self.pairing = Pairing::Checking(review);
        Ok(Response::Answer(answer))
    }
}

fn sent(owner: &Dialog<Rows>, scope: String, request: String, key: Request) -> Result<Event> {
    let (number, event) = owner.lookup(key)?.context("no durable result")?;
    Ok(Event::Sent {
        scope,
        request,
        number,
        event_id: encode(&event),
        delivered: owner.committed(number)?.is_some(),
    })
}
