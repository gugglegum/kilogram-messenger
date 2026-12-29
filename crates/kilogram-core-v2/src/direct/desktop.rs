//! Desktop views are local projections. Never transmit aliases, timestamps or positions.
use super::*;
use serde_json::json;

pub(super) fn apply_seen(owner: &mut Dialog<Rows>, seen: &mut Option<u64>) -> Result<()> {
    if let Some(n) = *seen
        && owner.frontier()?.number >= n
    {
        owner.storage.publish_card(Some(n))?;
        *seen = None;
    }
    Ok(())
}

impl Node {
    pub(super) fn desktop(&mut self, command: Command, events: &mut Vec<Event>) -> Result<Event> {
        match command {
            Command::Cards { more } => {
                if !more {
                    self.cards = Some(self.database.snapshot()?);
                }
                let mut rows = vec![];
                for mut card in self.cards.as_mut().context("missing cursor")?.page(32)? {
                    let peer = self.peers.get(&card.scope).context("missing peer")?;
                    if let Some(seen) = peer.seen {
                        card.read_through = card.read_through.max(seen.min(card.incoming.number));
                    }
                    let mut info = self.database.details(&card)?;
                    let count = card
                        .incoming
                        .number
                        .checked_add(card.outgoing.number)
                        .context("full history")?;
                    let mut incoming = card.incoming.number;
                    if let Some(owner) = &peer.owner
                        && let Some(item) = owner.pending.last()
                    {
                        let row = &item.original.row;
                        incoming = row.number;
                        info.last = Some((
                            row.text.chars().take(100).collect(),
                            *owner
                                .storage
                                .arrivals
                                .get(&incoming)
                                .context("missing timestamp")?,
                            false,
                            false,
                        ));
                    }
                    let read = peer
                        .seen
                        .unwrap_or(card.read_through)
                        .max(card.read_through);
                    let unread = incoming.checked_sub(read).context("wrong read marker")?;
                    let divider = if unread == 0 {
                        None
                    } else {
                        info.divider
                            .or(Some(count + read.saturating_sub(card.incoming.number)))
                    };
                    let times = if info.last.as_ref().is_some_and(|last| last.2) {
                        self.database.receipt_times(
                            card.scope,
                            card.outgoing.number,
                            &peer.read.observations,
                        )?
                    } else {
                        [None, None]
                    };
                    rows.push(json!({"scope":encode(&card.scope),"peer":card.peer.to_string(),"name":info.name,"draft":info.draft,"times":times,
                       "profile":info.profile,"pinned":info.pinned,"last":info.last,"anchor":info.anchor,"divider":divider,"unread":unread,
                       "incoming":incoming,"peer_read":peer.read.remote,"total":incoming+card.outgoing.number,"debt":card.outstanding}));
                }
                Ok(Event::Cards { rows })
            }
            Command::SaveContact { scope, name } => {
                self.database.set_alias(parse(&scope)?, Some(&name))?;
                Ok(Event::Updated)
            }
            Command::RemoveContact { scope } => {
                self.database.set_alias(parse(&scope)?, None)?;
                Ok(Event::Updated)
            }
            Command::DeleteChat { scope } => {
                let id = parse(&scope)?;
                let peer = self.peers.get_mut(&id).context("unknown contact")?;
                ensure!(peer.active, "contact not confirmed");
                let uncertain = match self.database.delete_chat(id) {
                    Ok(()) => false,
                    Err(CommitError::Unknown(_)) => true,
                    Err(err) => return Err(err.into()),
                };
                // The owner handles all commands and packets serially. Nothing
                // else can access the old writer between COMMIT and this drop.
                // A late packet or completion cannot restore the removed scope.
                peer.cancel = None;
                if let Some(link) = peer.link.take() {
                    pool::release(&link);
                }
                peer.routes.retire(id);
                self.peers.remove(&id);
                if self.selected.is_some_and(|(selected, _)| selected == id) {
                    self.selected = None;
                    self.exposed = None;
                    self.shown.clear();
                }
                ensure!(!uncertain, "unknown deletion");
                Ok(Event::Updated)
            }
            Command::Pin { scope, pinned } => {
                self.database.pin(parse(&scope)?, pinned)?;
                Ok(Event::Updated)
            }
            Command::Park {
                scope,
                view,
                anchor,
                draft,
            } => {
                let owner = self.selected(&scope, view)?;
                let id = owner.scope();
                let anchor = if let Some((pos, event, offset)) = anchor {
                    let before = owner.frontier()?.number;
                    if pos >= before + owner.storage.prefix().sent.number {
                        owner.flush()?;
                        self.peers
                            .get_mut(&id)
                            .context("missing peer")?
                            .flushed(before, events)?;
                    }
                    Some((pos, parse(&event)?, offset))
                } else {
                    None
                };
                let peer = self.peers.get_mut(&id).context("missing peer")?;
                if let Some(owner) = peer.owner.as_mut() {
                    apply_seen(owner, &mut peer.seen)?;
                }
                self.database
                    .park(id, anchor, &draft, &peer.read.observations)?;
                peer.read.observations.clear();
                Ok(Event::Updated)
            }
            Command::Seen {
                scope,
                view,
                number,
                event_id,
            } => {
                let event = parse(&event_id)?;
                ensure!(
                    self.exposed
                        .as_ref()
                        .is_some_and(|(n, e)| *n == number && e == &event_id)
                        || self.shown.contains(&(number, event_id)),
                    "not shown"
                );
                let owner = self.selected(&scope, view)?;
                let id = owner.scope();
                let saved = owner.frontier()?.number;
                ensure!(
                    number <= saved + owner.pending_count() as u64,
                    "wrong read boundary"
                );
                // Coalesce partial scrolls. A page is not a read receipt and
                // scrolling must not flush incoming text or write per row.
                ensure!(number >= owner.storage.read_through(), "stale read");
                let at_end = number == saved && owner.pending_count() == 0;
                let peer = self.peers.get_mut(&id).context("missing peer")?;
                ensure!(
                    peer.seen.is_none_or(|previous| number >= previous),
                    "stale read"
                );
                if at_end {
                    peer.owner
                        .as_mut()
                        .context("missing dialog")?
                        .storage
                        .publish_card(Some(number))?;
                    peer.seen = None;
                } else {
                    peer.seen = Some(number);
                }
                peer.read.advance(number, event);
                Ok(Event::Updated)
            }
            Command::Page {
                scope,
                view,
                start,
                limit,
                query,
            } => {
                ensure!((1..=160).contains(&limit), "bad page");
                let query = query.map(|q| q.trim().to_lowercase());
                ensure!(
                    query
                        .as_ref()
                        .is_none_or(|q| !q.is_empty() && q.len() <= 1024),
                    "bad search"
                );
                let owner = self.selected(&scope, view)?;
                let prefix = owner.storage.prefix();
                let saved = prefix
                    .sent
                    .number
                    .checked_add(prefix.received.number)
                    .context("history full")?;
                let total = saved + owner.pending_count() as u64;
                ensure!(start <= total, "bad offset");
                let end = total.min(start.saturating_add(limit as u64));
                let mut rows = vec![];
                let mut latest = None;
                let mut shown = Vec::new();
                let mut visit = |pos: u64, item: Item, time: i64, mine: bool, done: bool| {
                    if let Some(q) = &query {
                        if item.text.to_lowercase().contains(q) {
                            rows.push(json!(pos));
                        }
                    } else {
                        rows.push(
                            json!({"pos":pos,"item":item,"time":time,"mine":mine,"done":done}),
                        );
                        if !mine {
                            shown.push((item.number, item.event_id.clone()));
                            latest = Some(item);
                        }
                    }
                };
                owner.storage.timeline(
                    start.min(saved),
                    end.min(saved),
                    |pos, r, time, mine, done| {
                        visit(pos, Item::new((r.original.row, r.event)), time, mine, done);
                        Ok(())
                    },
                )?;
                for pos in start.max(saved)..end {
                    let p = &owner.pending[(pos - saved) as usize];
                    let time = *owner
                        .storage
                        .arrivals
                        .get(&p.original.row.number)
                        .context("missing timestamp")?;
                    visit(
                        pos,
                        Item::new((p.original.row.clone(), digest(&p.original)?)),
                        time,
                        false,
                        false,
                    );
                }
                if query.is_none() {
                    let id = parse(&scope)?;
                    let peer = self.peers.get(&id).context("no peer")?;
                    for row in &mut rows {
                        if row["mine"] == true {
                            let n = row["item"]["number"]
                                .as_u64()
                                .context("missing message number")?;
                            row["times"] = json!(self.database.receipt_times(
                                id,
                                n,
                                &peer.read.observations
                            )?);
                        }
                    }
                }
                if let Some(item) = latest {
                    self.expose(&scope, &item);
                    // The client keeps up to 160 rows and may fetch just a suffix.
                    // Deduplicate overlapping pages so a retained row stays eligible.
                    for identity in shown {
                        if let Some(pos) = self.shown.iter().position(|k| k == &identity) {
                            self.shown.remove(pos);
                        }
                        self.shown.push_back(identity);
                        if self.shown.len() > 320 {
                            self.shown.pop_front();
                        }
                    }
                }
                Ok(Event::Page {
                    scope,
                    view,
                    total,
                    start,
                    rows,
                })
            }
            _ => anyhow::bail!("invalid command"),
        }
    }
}
