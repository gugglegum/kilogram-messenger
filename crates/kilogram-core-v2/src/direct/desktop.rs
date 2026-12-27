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
                for card in self.cards.as_mut().context("missing cursor")?.page(32)? {
                    let mut info = self.database.details(&card)?;
                    let peer = self.peers.get(&card.scope).context("missing peer")?;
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
                    rows.push(json!({"scope":encode(&card.scope),"peer":card.peer.to_string(),"name":info.name,"draft":info.draft,
                       "pinned":info.pinned,"last":info.last,"anchor":info.anchor,"divider":divider,"unread":unread,
                       "total":incoming+card.outgoing.number,"debt":card.outstanding}));
                }
                Ok(Event::Cards { rows })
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
                self.database.park(id, anchor, &draft)?;
                Ok(Event::Updated)
            }
            Command::Seen {
                scope,
                view,
                number,
                event_id,
            } => {
                ensure!(
                    self.exposed.as_ref() == Some(&(number, event_id)),
                    "not shown"
                );
                let owner = self.selected(&scope, view)?;
                let id = owner.scope();
                let saved = owner.frontier()?.number;
                ensure!(
                    number <= saved + owner.pending_count() as u64,
                    "wrong read boundary"
                );
                if number <= saved {
                    owner.storage.publish_card(Some(number))?;
                } else {
                    self.peers.get_mut(&id).context("missing peer")?.seen = Some(number);
                }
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
                if let Some(item) = latest {
                    self.expose(&scope, &item);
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
