use super::*;
use admission::Link2;
use iroh::endpoint::Connection;
use owner::{Owner2, Purpose2};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

pub(super) struct Dispatch2 {
    pub c: u8,
    pub frame: wire::ParsedFrame2,
    valid: Arc<AtomicBool>,
    deadline: Instant,
    wall_deadline: u64,
    high_water: Arc<AtomicU64>,
    network: Option<Arc<discovery::NetworkFreshness2>>,
    route: kilogram_transport_iroh::RoutePolicy,
    _references: Option<window::RefPermit2>,
}
pub(super) struct PreparedBody2 {
    pub body: Value,
    pub references: window::RefPermit2,
}
pub(super) struct LiveWindow2 {
    pub body: Value,
    pub page_ids: Vec<Id>,
    pub page_next: u64,
    pub direct_ack: bool,
    pub ids: Vec<Id>,
    pub next: u64,
    pub _references: window::RefPermit2,
}
impl Dispatch2 {
    pub fn check(&self, connection: &Connection) -> Result<()> {
        ensure!(
            self.valid.load(Ordering::Acquire)
                && Instant::now() < self.deadline
                && connection.close_reason().is_none(),
            "dispatch permit invalid"
        );
        let wall = now()?;
        ensure!(
            self.network.as_ref().is_none_or(|proof| proof.is_current()),
            "LAN network observation expired"
        );
        ensure!(
            wall < self.wall_deadline && wall >= self.high_water.load(Ordering::Acquire),
            "dispatch clock/permission expired"
        );
        let paths = connection.paths();
        let path = paths
            .iter()
            .find(|p| p.is_selected())
            .context("no selected route")?;
        ensure!(
            match self.route {
                kilogram_transport_iroh::RoutePolicy::DirectOnly => path.is_ip(),
                kilogram_transport_iroh::RoutePolicy::RelayOnly => path.is_relay(),
                _ => path.is_ip() || path.is_relay(),
            },
            "dispatch route changed"
        );
        Ok(())
    }
}
pub(super) fn scope(selected: &wire::StaticSelection2) -> Result<Vec<Value>> {
    Ok(vec![
        b(selected.c()),
        b(selected.d()),
        b(selected.e()),
        b(selected.sid().context("SID")?.as_bytes()),
    ])
}
fn needs_prefix_repair(readable_next: u64, previous_next: u64, advertised_next: u64) -> bool {
    readable_next < previous_next.max(advertised_next)
}

fn cursor(next: u64, last: Option<Id>) -> Value {
    a([u(next), opt(last.map(b))])
}
pub(super) fn catalog(records: Vec<db::HistoryAuth>) -> Value {
    a(records.into_iter().map(|r| a([b(r.id), b(r.bytes)])))
}
/// After both Ready records, each side has committed both Genesis events
/// and their exact authority records. The wire catalog may omit only that
/// pinned reference. Historical/renewed credentials and repair stay complete.
fn live_catalog(
    mut records: BTreeMap<Id, Vec<u8>>,
    active: bool,
    initial: Option<Id>,
) -> Value {
    if active && let Some(id) = initial {
        records.remove(&id);
    }
    catalog(records.into_iter().map(|(id, bytes)| db::HistoryAuth { id, bytes }).collect())
}

pub(super) struct PrefixPlan2 {
    pub request: [u8; 16],
    pub lane: u8,
    pub start: u64,
    pub end: u64,
    pub head: bool,
    pub grant: Option<Id>,
}
type AuthenticatedItems2 = (Vec<Vec<u8>>, BTreeMap<Id, Vec<u8>>);
// An ACK advertisement is a hint, never a delivery receipt. At most three
// already advertised IDs may replay on reconnect. A query always reads the
// exact durable receipt, even below this transient cursor.
const ACK_CHECKPOINT: usize = 4;
pub(super) struct AckProgress2 {
    binding: Id,
    generation: u64,
    first: u64,
    ids: Vec<Id>,
}
impl Owner2 {
    pub(super) fn live_window(&mut self, c: u8, first: u64) -> Result<Option<LiveWindow2>> {
        let _timing = timing::span(timing::Metric::LiveWindow);
        let (s, _) = self.require(c, true)?;
        let schedule = hooks::load()?;
        if schedule.applies(c) && schedule.suspend_live {
            return Ok(None);
        }
        let count = self.repository.counts(c)?.debt.min(64) as usize;
        if count == 0 {
            return Ok(None);
        }
        let references = self.window.reserve(c, count)?;
        let mut sources = {
            let _timing = timing::span(timing::Metric::DebtPage);
            self.repository.debt_page(c, first, count.min(32))?
        };
        if sources.len() == 32 && count > 32 {
            let next = sources
                .last()
                .context("debt tail")?
                .ordinal
                .checked_add(1)
                .context("debt cursor")?;
            let _timing = timing::span(timing::Metric::DebtPage);
            sources.extend(self.repository.debt_page(c, next, count - 32)?);
        }
        if sources.is_empty() {
            return Ok(None);
        }
        // Reservation may conservatively exceed the remaining suffix; it is never borrowed by another C.
        let next = sources
            .last()
            .context("debt tail")?
            .ordinal
            .checked_add(1)
            .context("debt cursor")?;
        let ids = sources.iter().map(|e| e.id).collect::<Vec<_>>();
        let schedule = hooks::load()?;
        sources.retain(|source| !schedule.held(c, s.head.role, source.ordinal));
        if sources.is_empty() {
            return Ok(None);
        }
        let selected = self.selected(&s)?;
        // Each live exchange consumes only the first unheld page. Keep
        // barrier IDs for the whole window and completion IDs for that page.
        let chunk = &sources[..sources.len().min(16)];
        let mut records = BTreeMap::new();
        let mut page_ids = Vec::with_capacity(chunk.len());
        let mut page_next = first;
        let mut direct_ack = false;
        for source in chunk {
            let e = wire::ParsedEvent2::parse(&source.raw)?;
            ensure!(e.id() == source.id && e.core().n == source.ordinal, "live page source");
            page_next = e.core().n.checked_add(1).context("live cursor")?;
            direct_ack = chunk.len() == 1 && e.core().kind == 3 && db::scoped_context_index(c).is_some();
            page_ids.push(e.id());
            let id = e.core().author_auth;
            if let std::collections::btree_map::Entry::Vacant(slot) = records.entry(id) {
                slot.insert(self.repository.authority(c, id)?);
            }
        }
        let mut body = scope(&selected)?;
        body.extend([
            u(u64::from(s.head.role)),
            live_catalog(records, s.head.active, selected.proof().initial_authority(s.head.role)),
            a(chunk.iter().map(|e| a([u(2), b(&e.raw)]))),
        ]);
        let body = a(body);
        wire::encode(&body, wire::MAX_WIRE - 512)?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("page_ready");
        Ok(Some(LiveWindow2 {
            body,
            page_ids,
            page_next,
            direct_ack,
            ids,
            next: if sources.len() > chunk.len() { page_next } else { next },
            _references: references,
        }))
    }
    pub(super) fn delivery_items(&mut self, c: u8, body: &Value) -> Result<AuthenticatedItems2> {
        let _timing = timing::span(timing::Metric::DeliveryItems);
        let f = body.fields(7)?;
        let s = self.snapshot(c)?;
        Self::check_selected_scope(&self.selected(&s)?, f)?;
        ensure!(
            f[4].uint()? == u64::from(1 - s.head.role),
            "Deliver peer lane"
        );
        let items = wire::tagged_items(&f[6], wire::MAX_EVENT)?;
        let mut refs = Vec::with_capacity(items.len());
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            ensure!(item.format == 2, "UpgradeRequired");
            let event = wire::ParsedEvent2::parse(&item.raw)?;
            ensure!(event.core().role == 1 - s.head.role, "Deliver event lane");
            refs.push(event.core().author_auth);
            out.push(item.raw);
        }
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if timing::instant().is_some() && !refs.is_empty() {
            eprintln!("od2_live_catalog kind=delivery references={} supplied={}", refs.len(), f[5].list()?.len());
        }
        let records = wire::auth_records_for(&f[5], &refs)?.into_iter().collect();
        Ok((out, records))
    }
    pub(super) fn slot(&mut self, id: Id) -> Result<u8> {
        self.repository.context_slot_for_wire(id).context("unknown context")
    }
    pub(super) fn verify_frame(&mut self, link: &Link2, frame: &wire::ParsedFrame2) -> Result<()> {
        let _timing = timing::span(timing::Metric::VerifyFrame);
        ensure!(
            link.valid.load(Ordering::Acquire) && Instant::now() < link.deadline,
            "stale link"
        );
        let (s, current) = self.require(link.c, true)?;
        ensure!(
            frame
                .body()
                .value()
                .list()?
                .first()
                .context("frame context")?
                .fixed::<32>()?
                == s.head.context,
            "frame context pin"
        );
        let lease = self.leases[context_index(link.c)].as_ref().context("lease")?;
        ensure!(
            lease.generation == link.generation && lease.binding == link.binding,
            "connection generation changed"
        );
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if frame.body().kind() == wire::FrameKind::Deliver {
            db::direct_probe::mark("frame_signature");
        }
        frame.clone().verify(
            link.binding,
            current.peers[usize::from(1 - s.head.role)]
                .certificate()
                .device_id(),
        )?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if frame.body().kind() == wire::FrameKind::Deliver {
            db::direct_probe::mark("frame_checked");
        }
        Ok(())
    }
    pub(super) fn frame(
        &mut self,
        link: &Link2,
        kind: wire::FrameKind,
        body: Value,
        request: [u8; 16],
        references: Option<window::RefPermit2>,
    ) -> Result<Dispatch2> {
        let _timing = timing::span(timing::Metric::FrameSign);
        let (snapshot, current) = self.require(link.c, true)?;
        let lease = self.leases[context_index(link.c)].as_ref().context("lease")?;
        ensure!(
            lease.generation == link.generation && lease.binding == link.binding,
            "stale dispatch generation"
        );
        let events = match kind {
            wire::FrameKind::Deliver => Some(&body.fields(7)?[6]),
            wire::FrameKind::PrefixResp => Some(&body.fields(11)?[9]),
            _ => None,
        };
        if let Some(events) = events {
            for entry in wire::tagged_items(events, wire::MAX_EVENT)? {
                if entry.format == 2 {
                    let event = wire::ParsedEvent2::parse(&entry.raw)?;
                    if matches!(event.core().kind,
                        kilogram_protocol::replies_v1::DIRECT_KIND | kilogram_protocol::replies_v1::DIRECT_REVISION_KIND)
                    {
                        ensure!(super::group_transfer::supports_replies(&lease.connection), "Reply replay requires negotiated support");
                        self.current_reply_support(&snapshot, &current)?;
                    }
                    if event.core().kind == kilogram_protocol::reactions_v1::DIRECT_KIND {
                        ensure!(super::group_transfer::supports_reactions(&lease.connection), "Reaction replay requires negotiated support");
                        self.current_reaction_support(&snapshot, &current)?;
                    }
                }
            }
        }
        let body = wire::FrameBody2::parse(kind, &wire::encode(&body, wire::MAX_WIRE - 4)?)?;
        let frame = wire::ParsedFrame2::sign(body, link.binding, request, self.context_device(link.c)?)?;
        let peer = wire::ParsedRuntimeLocator2::parse(
            snapshot
                .spec
                .peer_locator
                .as_deref()
                .context("peer locator")?,
        )?;
        Ok(Dispatch2 {
            c: link.c,
            frame,
            valid: lease.valid.clone(),
            deadline: lease.deadline,
            wall_deadline: lease.wall_deadline,
            high_water: self.clock_high_water.clone(),
            network: self.network_freshness().cloned(),
            route: self.route.connection_policy(&peer)?,
            _references: references,
        })
    }
    pub(super) fn check_scope(&mut self, c: u8, body: &[Value]) -> Result<()> {
        let s = self.snapshot(c)?;
        Self::check_selected_scope(&self.selected(&s)?, body)
    }
    fn check_selected_scope(selected: &wire::StaticSelection2, body: &[Value]) -> Result<()> {
        ensure!(
            body.len() >= 4
                && body[0].fixed::<32>()? == selected.c()
                && body[1].fixed::<32>()? == selected.d()
                && body[2].fixed::<32>()? == selected.e()
                && body[3].text()? == selected.sid().context("SID")?,
            "frame selected scope/SID"
        );
        Ok(())
    }
    pub(super) fn head_body(&mut self, c: u8) -> Result<Value> {
        let _timing = timing::span(timing::Metric::HeadBody);
        let (s, _) = self.require(c, true)?;
        let selected = self.selected(&s)?;
        let heads = self.repository.frontiers(c)?;
        let own = usize::from(s.head.role);
        let peer = 1 - own;
        let repair = self.repository.repair_state(c)?;
        let mut body = scope(&selected)?;
        body.extend([
            cursor(heads.next[own], heads.tails[own]),
            cursor(heads.next[peer], heads.tails[peer]),
            a([
                u(if s.head.active { 5 } else { 2 }),
                opt(s.head.mode_ref.map(b)),
                a([opt(Some(u(0))), opt(Some(u(0)))]),
            ]),
            a([u(u64::from(s.head.blocked.is_some())), a([])]),
            a([
                u(64 - repair.pending),
                u((64 - repair.pending) * 64 * 1024),
                u(if repair.head.is_none() { 64 * 1024 } else { 0 }),
                u(16),
                u(wire::MAX_WIRE as u64),
                u(self.leases[context_index(c)]
                    .as_ref()
                    .context("lease")?
                    .wall_deadline),
                opt(repair.grant.map(|g| a([b(g.0), u(g.1), u(g.2)]))),
            ]),
        ]);
        Ok(a(body))
    }
    /// Return whether the peer has a source beyond our readable prefix.
    /// Consume this hint in the same Owner job, before any incoming write.
    pub(super) fn accept_head(&mut self, c: u8, body: &Value) -> Result<bool> {
        let f = body.fields(9)?;
        let (s, _) = self.require(c, true)?;
        let selected = self.selected(&s)?;
        Self::check_selected_scope(&selected, f)?;
        wire::ModeView2::parse(&f[6])?.check_selected(selected.proof())?;
        let source = f[4].fields(2)?;
        let next = source[0].uint()?;
        let last = wire::optional_id(&source[1])?;
        let readable = f[5].fields(2)?;
        let remote_next = readable[0].uint()?;
        ensure!(
            next > 0 && last.is_some() && remote_next > 0,
            "active cursor shape"
        );
        let own = self.repository.frontiers(c)?;
        let ownrole = usize::from(s.head.role);
        ensure!(
            remote_next <= own.next[ownrole],
            "peer readable beyond local source"
        );
        if let Some(id) = wire::optional_id(&readable[1])? {
            ensure!(
                self.repository
                    .source(c, s.head.role, remote_next - 1)?
                    .is_some_and(|e| e.id == id),
                "peer readable cursor ID"
            );
        }
        if next > s.head.peer_source_next {
            self.commit(
                &s,
                db::RuntimeOperation::PeerHead {
                    context: c,
                    fence: s.fence(now()?),
                    next,
                    last,
                },
                Purpose2::Peer,
                (0, 0),
            )?;
        } else if next == s.head.peer_source_next {
            ensure!(
                last == s.head.peer_source_last,
                "peer source cursor conflict"
            );
        }
        // PeerHead only advances the remembered high-water mark. A stale
        // announcement cannot hide a gap we knew about before this frame.
        Ok(needs_prefix_repair(
            own.next[1 - ownrole],
            s.head.peer_source_next,
            next,
        ))
    }
    pub(super) fn grant_repair(&mut self, c: u8) -> Result<()> {
        let (s, _) = self.require(c, true)?;
        let frontiers = self.repository.frontiers(c)?;
        let start = frontiers.next[usize::from(1 - s.head.role)];
        let end = s.head.peer_source_next;
        if start >= end || self.repository.pending(c, start)?.is_some() {
            return Ok(());
        }
        let mut r = self.repository.repair_state(c)?;
        if let Some((id, _, old_end, _)) = r.grant {
            if start < old_end {
                return Ok(());
            }
            let (s, _) = self.require(c, true)?;
            self.commit(
                &s,
                db::RuntimeOperation::Repair {
                    context: c,
                    fence: s.fence(now()?),
                    repair: db::HistoryRepair::CancelGrant { id },
                },
                Purpose2::Peer,
                (0, 0),
            )?;
            return Ok(());
        }
        let end = end.min(start.checked_add(256).context("repair window")?);
        if end <= start {
            return Ok(());
        }
        let need = (end - start) * db::FRAME_CREDIT;
        if r.repair_free < need {
            let (s, _) = self.require(c, true)?;
            let bytes = (need - r.repair_free).min(db::REPAIR_POOL - r.repair_free - r.outstanding);
            ensure!(bytes > 0, "repair pool exhausted");
            self.commit(
                &s,
                db::RuntimeOperation::Repair {
                    context: c,
                    fence: s.fence(now()?),
                    repair: db::HistoryRepair::Refill { bytes },
                },
                Purpose2::Peer,
                (0, 0),
            )?;
            return Ok(());
        }
        let (s, _) = self.require(c, true)?;
        self.commit(
            &s,
            db::RuntimeOperation::Repair {
                context: c,
                fence: s.fence(now()?),
                repair: db::HistoryRepair::Grant {
                    id: shared_admin::random()?,
                    start,
                    end,
                },
            },
            Purpose2::Peer,
            (0, 0),
        )?;
        r = self.repository.repair_state(c)?;
        ensure!(r.grant.is_some(), "repair grant missing");
        Ok(())
    }
    pub(super) fn prefix_request(
        &mut self,
        c: u8,
        request: [u8; 16],
    ) -> Result<Option<(Value, PrefixPlan2)>> {
        let _timing = timing::span(timing::Metric::PrefixRequest);
        let (s, _) = self.require(c, true)?;
        let selected = self.selected(&s)?;
        let heads = self.repository.frontiers(c)?;
        let schedule = hooks::load()?;
        if schedule.applies(c) && schedule.suspend_prefix {
            return Ok(None);
        }
        let lane = 1 - s.head.role;
        let start = heads.next[usize::from(lane)];
        if start >= s.head.peer_source_next {
            return Ok(None);
        }
        if self.repository.pending(c, start)?.is_some() {
            return Ok(None);
        }
        let repair = self.repository.repair_state(c)?;
        let Some((id, grant_start, grant_end, _)) = repair.grant else {
            return Ok(None);
        };
        if start >= grant_end {
            return Ok(None);
        }
        ensure!(grant_start <= start, "repair grant frontier");
        let head = repair.pending == 64;
        if head && repair.head.is_some() {
            return Ok(None);
        }
        let count = if head { 1 } else { 16.min(64 - repair.pending) };
        if count == 0 {
            return Ok(None);
        }
        let end = start
            .checked_add(count)
            .context("prefix end")?
            .min(s.head.peer_source_next)
            .min(grant_end);
        let credit = a([
            u(64 - repair.pending),
            u((64 - repair.pending) * 64 * 1024),
            u(if repair.head.is_none() { 64 * 1024 } else { 0 }),
            u(if head { 1 } else { 16 }),
            u(if head {
                68 * 1024
            } else {
                wire::MAX_WIRE as u64
            }),
            u(self.leases[context_index(c)]
                .as_ref()
                .context("lease")?
                .wall_deadline),
            opt(Some(a([b(id), u(grant_start), u(grant_end)]))),
        ]);
        let mut body = scope(&selected)?;
        body.extend([
            u(u64::from(lane)),
            u(start),
            u(end),
            opt(heads.tails[usize::from(lane)].map(b)),
            credit,
        ]);
        Ok(Some((
            a(body),
            PrefixPlan2 {
                request,
                lane,
                start,
                end,
                head,
                grant: Some(id),
            },
        )))
    }
    pub(super) fn prefix_response(&mut self, c: u8, request: &Value) -> Result<PreparedBody2> {
        let _timing = timing::span(timing::Metric::PrefixResponse);
        let f = request.fields(9)?;
        let (s, _) = self.require(c, true)?;
        let selected = self.selected(&s)?;
        Self::check_selected_scope(&selected, f)?;
        ensure!(
            f[4].uint()? == u64::from(s.head.role),
            "prefix own source lane"
        );
        let start = f[5].uint()?;
        let end = f[6].uint()?;
        let credit = f[8].fields(7)?;
        ensure!(
            start > 0 && end > start && end - start <= 256 && credit[5].uint()? > now()?,
            "prefix range/deadline"
        );
        let heads = self.repository.frontiers(c)?;
        ensure!(
            start < heads.next[usize::from(s.head.role)],
            "prefix unavailable"
        );
        ensure!(
            wire::optional_id(&f[7])?
                == self
                    .repository
                    .source(c, s.head.role, start - 1)?
                    .map(|r| r.id),
            "prefix previous source"
        );
        let count = (end - start)
            .min(heads.next[usize::from(s.head.role)] - start)
            .min(credit[3].uint()?)
            .min(if credit[0].uint()? == 0 {
                1
            } else {
                credit[0].uint()?
            })
            .min(32) as usize;
        ensure!(count > 0, "prefix zero credit");
        let references = self.window.reserve(c, count)?;
        let sources = self.repository.source_page(c, s.head.role, start, count)?;
        ensure!(sources.len() == count, "source page cardinality");
        let mut records = BTreeMap::new();
        for source in &sources {
            let e = wire::ParsedEvent2::parse(&source.raw)?;
            let id = e.core().author_auth;
            records
                .entry(id)
                .or_insert(self.repository.authority(c, id)?);
        }
        let actual_end = start
            .checked_add(sources.len() as u64)
            .context("prefix actual end")?;
        let mut body = scope(&selected)?;
        body.extend([
            u(u64::from(s.head.role)),
            u(start),
            u(actual_end),
            cursor(
                heads.next[usize::from(s.head.role)],
                heads.tails[usize::from(s.head.role)],
            ),
            catalog(
                records
                    .into_iter()
                    .map(|(id, bytes)| db::HistoryAuth { id, bytes })
                    .collect(),
            ),
            a(sources.into_iter().map(|e| a([u(2), b(e.raw)]))),
            u(u64::from(actual_end < heads.next[usize::from(s.head.role)])),
        ]);
        let result = a(body);
        ensure!(
            wire::encode(&result, wire::MAX_WIRE - 512)?.len() + 512 <= credit[4].uint()? as usize,
            "prefix complete wire credit"
        );
        Ok(PreparedBody2 {
            body: result,
            references,
        })
    }
    pub(super) fn prefix_items(
        &mut self,
        c: u8,
        body: &Value,
        plan: &PrefixPlan2,
    ) -> Result<AuthenticatedItems2> {
        let f = body.fields(11)?;
        self.check_scope(c, f)?;
        ensure!(
            f[4].uint()? == u64::from(plan.lane)
                && f[5].uint()? == plan.start
                && f[6].uint()? >= plan.start
                && f[6].uint()? <= plan.end,
            "prefix response correlation"
        );
        let items = wire::tagged_items(&f[9], wire::MAX_EVENT)?;
        ensure!(
            items.len() as u64 == f[6].uint()? - plan.start && (!plan.head || items.len() <= 1),
            "prefix response count"
        );
        let mut ids = Vec::with_capacity(items.len());
        let mut out = Vec::with_capacity(items.len());
        for (offset, item) in items.into_iter().enumerate() {
            ensure!(item.format == 2, "UpgradeRequired");
            let e = wire::ParsedEvent2::parse(&item.raw)?;
            ensure!(
                e.core().role == plan.lane && e.core().n == plan.start + offset as u64,
                "prefix sequential slots"
            );
            ids.push(e.core().author_auth);
            out.push(item.raw);
        }
        let records = wire::auth_records_for(&f[8], &ids)?.into_iter().collect();
        Ok((out, records))
    }
    pub(super) fn complete_body(&mut self, c: u8, request: [u8; 16], ids: &[Id]) -> Result<Value> {
        let s = self.snapshot(c)?;
        let mut body = scope(&self.selected(&s)?)?;
        body.extend([b(request), a(ids.iter().map(b))]);
        Ok(a(body))
    }
    fn advertised_prefix(&self, c: u8, first: u64) -> Result<AckProgress2> {
        let slot = context_index(c);
        let lease = self.leases[slot].as_ref().context("NeedAdmission")?;
        let ids = self.advertised[slot].as_ref()
            .filter(|last| last.binding == lease.binding && last.generation == lease.generation
                && last.first == first)
            .map_or_else(Vec::new, |last| last.ids.clone());
        Ok(AckProgress2 {
            binding: lease.binding,
            generation: lease.generation,
            first,
            ids,
        })
    }

    /// The caller retained the exact signed bytes until ReceiveText committed.
    /// No cursor update here: only a successful write can advertise this ID.
    pub(super) fn pushed_receipt(
        &mut self,
        c: u8,
        receipt: wire::ParsedReceipt2,
    ) -> Result<Option<(Value, AckProgress2)>> {
        let (s, _) = self.require(c, true)?;
        let mut progress = self.advertised_prefix(c, s.head.ack_next)?;
        let fields = receipt.fields();
        ensure!(fields.lane == 1 - s.head.role, "live receipt lane");
        if progress.first.checked_add(progress.ids.len() as u64) != Some(fields.n) {
            return Ok(None);
        }
        let selected = self.selected(&s)?;
        let auth = fields.receiver_auth;
        let initial = selected.proof().initial_authority(s.head.role);
        let mut records = BTreeMap::new();
        if !s.head.active || Some(auth) != initial {
            records.insert(auth, self.repository.authority(c, auth)?);
        }
        let mut body = scope(&selected)?;
        body.extend([
            u(u64::from(fields.lane)),
            live_catalog(records, s.head.active, initial),
            a([a([u(2), b(receipt.raw())])]),
            a([]),
        ]);
        let id = receipt.id();
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        {
            db::direct_probe::mark("direct_body");
            eprintln!("ack_trace_selected c={c} queried=false n={} event={} receipt={} direct=true",
                fields.n, hex(&fields.event), hex(&id));
        }
        progress.ids.push(id);
        Ok(Some((a(body), progress)))
    }

    pub(super) fn ack_body(
        &mut self,
        c: u8,
        query: Option<&Value>,
    ) -> Result<(Value, Option<AckProgress2>)> {
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("ack_select");
        let _timing = timing::span(timing::Metric::AckBody);
        let (s, _) = self.require(c, true)?;
        let selected = self.selected(&s)?;
        let lane = 1 - s.head.role;
        let mut receipts = Vec::new();
        let mut missing = Vec::new();
        let mut progress = None;
        if let Some(query) = query {
            let f = query.fields(6)?;
            Self::check_selected_scope(&selected, f)?;
            ensure!(f[4].uint()? == u64::from(lane), "ACK query peer lane");
            let frontier = self.repository.frontiers(c)?.next[usize::from(lane)];
            for slot in f[5].list()? {
                let p = slot.fields(2)?;
                let n = p[0].uint()?;
                let id = p[1].fixed::<32>()?;
                if n < frontier {
                    let source = self
                        .repository
                        .source(c, lane, n)?
                        .context("receipt source")?;
                    ensure!(source.id == id, "ACK query source ID");
                    receipts.extend(self.repository.receipts(c, n, 1)?);
                } else {
                    missing.push(a([u(n), b(id)]));
                }
            }
        } else {
            let mut page = self.advertised_prefix(c, s.head.ack_next)?;
            let start = page.first.checked_add(page.ids.len() as u64).context("ACK cursor")?;
            receipts = self.repository.receipts(c, start, 16)?;
            if !receipts.is_empty() {
                page.ids.extend(receipts.iter().map(|r| r.id));
                progress = Some(page);
            }
        }
        let mut records = BTreeMap::new();
        for r in &receipts {
            let parsed = wire::ParsedReceipt2::parse(&r.raw)?;
            let id = parsed.fields().receiver_auth;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            eprintln!("ack_trace_selected c={c} queried={} n={} event={} receipt={}",
                query.is_some(), parsed.fields().n, hex(&parsed.fields().event), hex(&parsed.id()));
            if let std::collections::btree_map::Entry::Vacant(slot) = records.entry(id) {
                slot.insert(self.repository.authority(c, id)?);
            }
        }
        let mut body = scope(&selected)?;
        body.extend([
            u(u64::from(lane)),
            live_catalog(records, s.head.active, selected.proof().initial_authority(s.head.role)),
            a(receipts.into_iter().map(|r| a([u(2), b(r.raw)]))),
            a(missing),
        ]);
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("ack_body");
        Ok((a(body), progress))
    }
    pub(super) fn ack_items(&mut self, c: u8, body: &Value) -> Result<AuthenticatedItems2> {
        let _timing = timing::span(timing::Metric::AckItems);
        let f = body.fields(8)?;
        let s = self.snapshot(c)?;
        Self::check_selected_scope(&self.selected(&s)?, f)?;
        ensure!(f[4].uint()? == u64::from(s.head.role), "ACK lane");
        let items = wire::tagged_items(&f[6], wire::MAX_RECEIPT)?;
        let mut refs = Vec::with_capacity(items.len());
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            ensure!(item.format == 2, "UpgradeRequired");
            refs.push(
                wire::ParsedReceipt2::parse(&item.raw)?
                    .fields()
                    .receiver_auth,
            );
            out.push(item.raw);
        }
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if timing::instant().is_some() && !refs.is_empty() {
            eprintln!("od2_live_catalog kind=receipt references={} supplied={}", refs.len(), f[5].list()?.len());
        }
        let records = wire::auth_records_for(&f[5], &refs)?.into_iter().collect();
        Ok((out, records))
    }
    pub(super) fn ack_progress(&mut self, c: u8, progress: AckProgress2) -> Result<()> {
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("progress");
        let _timing = timing::span(timing::Metric::AckProgress);
        let (s, _) = self.require(c, true)?;
        let slot = context_index(c);
        let lease = self.leases[slot].as_ref().context("NeedAdmission")?;
        ensure!(lease.binding == progress.binding && lease.generation == progress.generation,
            "ACK lease changed");
        if progress.first < s.head.ack_next {
            // A concurrent page already checkpointed this prefix. Any tail
            // remains selectable from the durable cursor.
            return Ok(());
        }
        ensure!(progress.first == s.head.ack_next, "ACK cursor changed");
        if let Some(last) = &self.advertised[slot]
            && last.binding == lease.binding && last.generation == lease.generation
            && last.first == progress.first
        {
            let old = &last.ids;
            if old.starts_with(&progress.ids) {
                return Ok(());
            }
            ensure!(progress.ids.starts_with(old), "ACK prefix changed");
        }
        if db::scoped_context_index(c).is_some() && progress.ids.len() < ACK_CHECKPOINT {
            self.advertised[slot] = Some(progress);
            return Ok(());
        }
        // The normal transaction rechecks every ID against the signed
        // receipts and checks the live lease again at the final write gate.
        self.commit(
            &s,
            db::RuntimeOperation::AckProgress {
                context: c,
                fence: s.fence(now()?),
                first: progress.first,
                ids: progress.ids,
            },
            Purpose2::Peer,
            (0, 0),
        )?;
        self.advertised[slot] = None;
        Ok(())
    }
    pub(super) fn ack_query(&mut self, c: u8, end: u64) -> Result<Option<PreparedBody2>> {
        let _timing = timing::span(timing::Metric::AckQuery);
        let count = self.repository.counts(c)?.debt.min(16) as usize;
        if count == 0 {
            return Ok(None);
        }
        let (s, _) = self.require(c, true)?;
        let selected = self.selected(&s)?;
        let references = self.window.reserve(c, count)?;
        let mut debt = self.repository.debt_page(c, 1, count)?;
        ensure!(debt.len() == count, "debt page cardinality");
        debt.retain(|entry| entry.ordinal < end);
        if debt.is_empty() {
            return Ok(None);
        }
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        for item in &debt {
            eprintln!("ack_trace_query c={c} n={} event={}", item.ordinal, hex(&item.id));
        }
        let mut body = scope(&selected)?;
        body.extend([
            u(u64::from(s.head.role)),
            a(debt.iter().map(|r| a([u(r.ordinal), b(r.id)]))),
        ]);
        Ok(Some(PreparedBody2 {
            body: a(body),
            references,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{a, b, live_catalog, needs_prefix_repair};
    use std::collections::BTreeMap;

    #[test]
    fn only_ready_genesis_authority_may_be_omitted() {
        let pinned = [1; 32];
        let renewed = [2; 32];
        let records = BTreeMap::from([(pinned, vec![7]), (renewed, vec![8])]);
        let all = a([a([b(pinned), b([7])]), a([b(renewed), b([8])])]);
        assert_eq!(live_catalog(records.clone(), false, Some(pinned)), all);
        assert_eq!(live_catalog(records.clone(), true, None), all);
        assert_eq!(live_catalog(records.clone(), true, Some([3; 32])), all);
        assert_eq!(
            live_catalog(records, true, Some(pinned)),
            a([a([b(renewed), b([8])])])
        );
    }


    #[test]
    fn head_does_not_hide_a_known_gap() {
        assert!(!needs_prefix_repair(5, 5, 5));
        assert!(!needs_prefix_repair(5, 4, 3));
        assert!(needs_prefix_repair(5, 5, 6));
        assert!(needs_prefix_repair(5, 6, 5));
        assert!(needs_prefix_repair(5, 6, 4));
        assert!(!needs_prefix_repair(u64::MAX, u64::MAX, u64::MAX));
    }
}
