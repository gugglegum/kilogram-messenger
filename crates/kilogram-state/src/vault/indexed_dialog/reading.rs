//! Bounded local reading state, written by the history owner.
use super::*;
use serde::{Deserialize, Serialize};

const DIRECT_SLOTS: u8 = 2 * contacts::MAX_CONTEXTS as u8;
pub(super) const SLOTS: u8 = DIRECT_SLOTS + groups::RECORD_LIMIT as u8;
const CAP: usize = 8 * 1024;
pub(super) const PREPAID: u64 = SLOTS as u64 * (CAP as u64 + 1097);
pub const EXACT_LIMIT: usize = 64;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum Target {
    Direct(contacts::ContextRef),
    Room(Id),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Scope {
    Direct { context: contacts::ContextRef, view: Id },
    Room { id: Id, channel: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DirectPoint {
    pub event: Id,
    pub role: u8,
    pub before: [u64; 2],
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct SealedDirectAnchor {
    context: contacts::ContextRef,
    view: Id,
    point: DirectPoint,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Point {
    Direct(DirectPoint),
    Room(groups::Position),
}

impl Point {
    pub fn event(self) -> Id {
        match self {
            Self::Direct(point) => point.event,
            Self::Room(point) => point.event,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Entry {
    arrival: u64,
    point: Point,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub target: Target,
    pub binding: u64,
    pub revision: u64,
    pub anchor_revision: u64,
    pub cut: u64,
    pub untracked_history: bool,
    pub exact_count: usize,
    pub overflow: bool,
    pub exact: Vec<(u64, Id)>,
    pub first: Option<Point>,
    pub overflow_last: Option<Point>,
    pub anchor: Option<Point>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Change {
    Visible(Vec<(u64, Id)>),
    Through(u64),
    Park { expected: u64, point: Point },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Mark {
    pub target: Target,
    pub binding: u64,
    pub change: Change,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Slot {
    version: u8,
    incarnation: Id,
    binding: u64,
    scope: Option<Scope>,
    untracked_history: bool,
    cut: u64,
    revision: u64,
    anchor_revision: u64,
    exact: Vec<Entry>,
    overflow: Option<(u64, Entry)>,
    anchor: Option<Point>,
    exhausted: bool,
}

impl Slot {
    fn empty(incarnation: Id, binding: u64) -> Self {
        Self {
            version: 1, incarnation, binding, scope: None, untracked_history: false,
            cut: 0, revision: 0, anchor_revision: 0, exact: Vec::new(), overflow: None,
            anchor: None, exhausted: false,
        }
    }

    fn bind(&mut self, scope: Scope, untracked_history: bool, generation: u64) {
        *self = Self::empty(self.incarnation, generation);
        self.scope = Some(scope);
        self.untracked_history = untracked_history;
    }

    fn summary(&self, target: Target) -> Summary {
        Summary {
            target, binding: self.binding, revision: self.revision,
            anchor_revision: self.anchor_revision, cut: self.cut,
            untracked_history: self.untracked_history,
            exact_count: self.exact.len(),
            overflow: self.overflow.is_some(),
            exact: self.exact.iter().map(|row| (row.arrival, row.point.event())).collect(),
            first: self.exact.first().map(|row| row.point),
            overflow_last: self.overflow.map(|(_, last)| last.point), anchor: self.anchor,
        }
    }

    fn arrive(&mut self, point: Point) {
        if self.exhausted {
            return;
        }
        let Some(next) = self.cut.checked_add(1) else {
            self.exhausted = true;
            return;
        };
        self.cut = next;
        let entry = Entry { arrival: next, point };
        match self.overflow.as_mut() {
            Some((_, last)) => *last = entry,
            None if self.exact.len() == EXACT_LIMIT => self.overflow = Some((next, entry)),
            None => self.exact.push(entry),
        }
    }

    fn check(&self, incarnation: Id, room: bool) -> bool {
        let point_matches = |point: Point| match (self.scope, point) {
            (Some(Scope::Direct { .. }), Point::Direct(point)) => {
                point.role < 2 && !point.before.contains(&0) && point.event != [0; 32]
            }
            (Some(Scope::Room { .. }), Point::Room(point)) => point.height != 0 && point.event != [0; 32],
            _ => false,
        };
        self.version == 1 && self.incarnation == incarnation && self.binding != 0
            && self.exact.len() <= EXACT_LIMIT
            && self.scope.is_none_or(|scope| matches!(scope, Scope::Room { .. }) == room)
            && self.exact.windows(2).all(|rows| rows[0].arrival < rows[1].arrival)
            && self.exact.iter().all(|row| row.arrival != 0 && row.arrival <= self.cut && point_matches(row.point))
            && self.anchor.is_none_or(point_matches)
            && self.overflow.is_none_or(|(lo, last)| {
                lo != 0 && lo <= last.arrival && last.arrival == self.cut
                    && self.exact.last().is_none_or(|row| row.arrival < lo) && point_matches(last.point)
            })
    }
}

fn key(slot: u8) -> Result<Key> {
    if slot >= SLOTS {
        return Err(Error::Bound("reading slot"));
    }
    let id = history_types::hash_parts(b"kg:reading-slot/v1", &[&[slot]]);
    Key::hash(contacts::MAX_CONTEXTS as u8, Namespace::Account, id)
}

fn direct_slot(c: u8) -> u8 {
    scoped_contacts::ScopedSlot::from_tag(c).map_or(c, |slot| contacts::MAX_CONTEXTS as u8 + slot.ordinal())
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>> Work<'_, N, V> {
    fn load_reading(&mut self, index: u8) -> Result<Option<Slot>> {
        let Some(raw) = self.get(key(index)?)? else { return Ok(None) };
        if raw.len() > CAP {
            return Ok(None);
        }
        let Ok(slot) = postcard::from_bytes::<Slot>(&raw) else { return Ok(None) };
        if !slot.check(self.root.incarnation, index >= DIRECT_SLOTS)
            || postcard::to_allocvec(&slot).ok().as_deref() != Some(&raw[..])
        {
            return Ok(None);
        }
        Ok(Some(slot))
    }

    fn save_reading(&mut self, index: u8, slot: &Slot) -> Result<()> {
        let raw = postcard::to_allocvec(slot).map_err(|_| Error::Bound("reading codec"))?;
        let reserved = CAP.checked_sub(raw.len()).ok_or(Error::Bound("reading codec"))?;
        self.put(key(index)?, &raw, reserved as u64, true)
    }

    fn reading_direct_target(&self, c: u8) -> Result<contacts::ContextRef> {
        let directory = self.root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
        let relationship = if let Some(slot) = scoped_contacts::ScopedSlot::from_tag(c) {
            directory.scoped.as_ref().ok_or(Error::OwnerMismatch)?.pair(slot)?.card
        } else {
            directory.directory.relationships.get(usize::from(c) / 2).ok_or(Error::OwnerMismatch)?.id
        };
        Ok(contacts::ContextRef { relationship, context: self.root.context_id(c)? })
    }

    fn reading_resolve(&self, target: contacts::ContextRef) -> Result<u8> {
        let directory = self.root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
        if let Some(slot) = directory.scoped.as_ref().and_then(|scoped| scoped.resolve(target)) {
            return Ok(slot.tag());
        }
        Ok(directory.directory.resolve(target)?.ordinal())
    }

    fn reading_generation(&self) -> Result<u64> {
        self.root.generation.checked_add(1).ok_or(Error::Bound("reading binding"))
    }

    pub(super) fn initialize_reading(&mut self) -> Result<()> {
        let generation = self.reading_generation()?;
        for index in 0..SLOTS {
            self.save_reading(index, &Slot::empty(self.root.incarnation, generation))?;
        }
        let direct = (0..contacts::MAX_CONTEXTS as u8).chain(self.root.contacts.as_ref()
            .and_then(|root| root.scoped.as_ref()).into_iter().flat_map(|root| root.slots().map(|slot| slot.tag())))
            .filter(|&c| self.root.context_id(c).is_ok()).collect::<Vec<_>>();
        for c in direct {
            let heads = match self.history_view(c) {
                Ok((_, heads)) => heads,
                Err(Error::HistoryUnavailable) => continue,
                Err(err) => return Err(err),
            };
            self.reading_bind_direct(c, heads.view, heads.frontiers.iter().any(|&frontier| frontier > 1))?;
        }
        for id in self.group_ids()?.into_vec() {
            let record = self.group_record(id)?.ok_or(Error::Integrity("reading room catalogue"))?;
            self.reading_bind_room(Scope::Room { id, channel: record.kind()? == kilogram_protocol::channels_v1::Kind::Channel },
                !record.events.is_empty())?;
        }
        Ok(())
    }

    pub(super) fn reading_bind_direct(&mut self, c: u8, view: Id, legacy: bool) -> Result<()> {
        if !self.root.layout.reading() {
            return Ok(());
        }
        let index = direct_slot(c);
        if let Some(mut slot) = self.load_reading(index)? {
            if slot.scope.is_none() {
                slot.bind(Scope::Direct { context: self.reading_direct_target(c)?, view }, legacy,
                          self.reading_generation()?);
                self.save_reading(index, &slot)?;
            }
        }
        Ok(())
    }

    pub(super) fn capture_sealed_direct_anchor(&mut self, c: u8) -> Result<Option<SealedDirectAnchor>> {
        if !self.root.layout.reading() { return Ok(None); }
        let Some(slot) = self.load_reading(direct_slot(c))? else { return Ok(None); };
        let Some(Point::Direct(point)) = slot.anchor else { return Ok(None); };
        let Some(Scope::Direct { context, view }) = slot.scope else {
            return Err(Error::Integrity("reading anchor scope"));
        };
        let known = SealedDirectAnchor { context, view, point };
        self.sealed_direct_anchor_cursor(c, known)?;
        Ok(Some(known))
    }

    pub(super) fn sealed_direct_anchor_cursor(&mut self, c: u8, known: SealedDirectAnchor) -> Result<HistoryCursor> {
        let (_, heads) = self.history_view(c)?;
        if known.context != self.reading_direct_target(c)? || known.view != heads.view {
            return Err(Error::InvalidCursor);
        }
        self.reading_direct_cursor_to_end(c, known.point)
    }

    pub(super) fn reading_release_direct(&mut self, c: u8) -> Result<()> {
        if self.root.layout.reading() && self.load_reading(direct_slot(c))?.is_some() {
            self.save_reading(direct_slot(c), &Slot::empty(self.root.incarnation, self.reading_generation()?))?;
        }
        Ok(())
    }

    fn reading_room_slot(&mut self, scope: Scope) -> Result<Option<(u8, Slot)>> {
        for i in DIRECT_SLOTS..SLOTS {
            if let Some(slot) = self.load_reading(i)? {
                if slot.scope == Some(scope) {
                    return Ok(Some((i, slot)));
                }
            }
        }
        Ok(None)
    }

    fn reading_bind_room(&mut self, scope: Scope, legacy: bool) -> Result<()> {
        for i in DIRECT_SLOTS..SLOTS {
            if let Some(mut slot) = self.load_reading(i)? {
                if slot.scope.is_none() {
                    slot.bind(scope, legacy, self.reading_generation()?);
                    return self.save_reading(i, &slot);
                }
            }
        }
        Ok(())
    }

    pub(super) fn reading_release_room(&mut self, record: &groups::Record) -> Result<()> {
        if self.root.layout.reading() {
            let scope = Scope::Room { id: record.id(), channel: record.kind()? == kilogram_protocol::channels_v1::Kind::Channel };
            if let Some((i, _)) = self.reading_room_slot(scope)? {
                self.save_reading(i, &Slot::empty(self.root.incarnation, self.reading_generation()?))?;
            }
        }
        Ok(())
    }

    pub(super) fn reading_arrivals_direct(&mut self, c: u8, view: Id, points: Vec<DirectPoint>) -> Result<()> {
        if !self.root.layout.reading() || points.is_empty() {
            return Ok(());
        }
        let index = direct_slot(c);
        let scope = Scope::Direct { context: self.reading_direct_target(c)?, view };
        if let Some(mut slot) = self.load_reading(index)? {
            if slot.scope == Some(scope) {
                for point in points {
                    let point = Point::Direct(point);
                    slot.arrive(point);
                    if self.root.layout.notifications() && let Scope::Direct { context, view } = scope {
                        self.incoming.push(notifications::Incoming {
                            scope: notifications::Scope::Direct { context, view }, point,
                        });
                    }
                }
                slot.revision = self.reading_generation()?;
                self.save_reading(index, &slot)?;
            }
        }
        Ok(())
    }

    pub(super) fn reading_arrivals_room(&mut self, record: &groups::Record, new_room: bool,
                                      points: Vec<groups::Position>) -> Result<()> {
        if !self.root.layout.reading() || (!new_room && points.is_empty()) {
            return Ok(());
        }
        let scope = Scope::Room { id: record.id(), channel: record.kind()? == kilogram_protocol::channels_v1::Kind::Channel };
        if new_room {
            self.reading_bind_room(scope, false)?;
        }
        if !points.is_empty() {
            if let Some((i, mut slot)) = self.reading_room_slot(scope)? {
                for point in points {
                    let point = Point::Room(point);
                    slot.arrive(point);
                    if self.root.layout.notifications() && record.phase == groups::Phase::Active
                        && let Some(local) = &record.local && let Scope::Room { id, channel } = scope
                    {
                        self.incoming.push(notifications::Incoming {
                            scope: notifications::Scope::Room { id, channel, leaf: local.data.id, device: local.data.peer.device },
                            point,
                        });
                    }
                }
                slot.revision = self.reading_generation()?;
                self.save_reading(i, &slot)?;
            }
        }
        Ok(())
    }

    fn reading_find(&mut self, target: Target) -> Result<Option<(u8, Slot)>> {
        if !self.root.layout.reading() {
            return Ok(None);
        }
        match target {
            Target::Direct(context) => {
                let c = self.reading_resolve(context)?;
                let (_, heads) = match self.history_view(c) {
                    Ok(value) => value,
                    Err(Error::HistoryUnavailable) => return Ok(None),
                    Err(err) => return Err(err),
                };
                let i = direct_slot(c);
                let scope = Scope::Direct { context, view: heads.view };
                Ok(self.load_reading(i)?.filter(|slot| slot.scope == Some(scope)).map(|slot| (i, slot)))
            }
            Target::Room(id) => {
                let Some(record) = self.group_record(id)? else { return Ok(None) };
                self.reading_room_slot(Scope::Room { id, channel: record.kind()? == kilogram_protocol::channels_v1::Kind::Channel })
            }
        }
    }

    pub(super) fn reading_validate(&mut self, mark: &Mark) -> Result<()> {
        let (_, slot) = self.reading_find(mark.target)?.ok_or(Error::HistoryUnavailable)?;
        if slot.exhausted || mark.binding != slot.binding {
            return Err(Error::Conflict);
        }
        match &mark.change {
            Change::Visible(entries) if !entries.is_empty() && entries.len() <= EXACT_LIMIT => Ok(()),
            Change::Through(cut) if *cut <= slot.cut => Ok(()),
            Change::Park { expected, point } if *expected == slot.anchor_revision => {
                self.reading_check_point(mark.target, *point).map(|_| ())
            }
            _ => Err(Error::Conflict),
        }
    }

    pub(super) fn reading_apply(&mut self, mark: Mark) -> Result<()> {
        let (i, mut slot) = self.reading_find(mark.target)?.ok_or(Error::HistoryUnavailable)?;
        let old = slot.clone();
        match mark.change {
            Change::Visible(entries) => slot.exact.retain(|row| !entries.contains(&(row.arrival, row.point.event()))),
            Change::Through(cut) => {
                slot.exact.retain(|row| row.arrival > cut);
                slot.untracked_history = false;
                slot.overflow = slot.overflow.and_then(|(lo, last)| {
                    (cut < last.arrival).then(|| (lo.max(cut + 1), last))
                });
            }
            Change::Park { point, .. } => {
                if slot.anchor != Some(point) {
                    slot.anchor = Some(point);
                    slot.anchor_revision = self.reading_generation()?;
                }
            }
        }
        if slot == old {
            return Ok(());
        }
        slot.revision = self.reading_generation()?;
        self.save_reading(i, &slot)
    }

    fn reading_check_point(&mut self, target: Target, point: Point) -> Result<Option<HistoryCursor>> {
        match (target, point) {
            (Target::Direct(context), Point::Direct(point)) => {
                let c = self.reading_resolve(context)?;
                self.reading_direct_cursor(c, point).map(Some)
            }
            (Target::Room(id), Point::Room(point)) => {
                let record = self.group_record(id)?.ok_or(Error::HistoryUnavailable)?;
                if point.height == 0 || record.events.binary_search(&point).is_err() {
                    return Err(Error::SnapshotUnavailable);
                }
                Ok(None)
            }
            _ => Err(Error::Conflict),
        }
    }
}

impl RuntimeRepository {
    pub fn replies_layout(&self) -> Result<groups::Layout> {
        let mut layout = self.reading_layout()?;
        layout.upgrade = self.store.root.contacts.as_ref().and_then(|root| root.replies_upgrade.clone());
        Ok(layout)
    }

    pub fn reactions_layout(&self) -> Result<groups::Layout> {
        let mut layout = self.replies_layout()?;
        layout.upgrade = self.store.root.contacts.as_ref().and_then(|root| root.reactions_upgrade.clone());
        Ok(layout)
    }

    pub fn forwarding_layout(&self) -> Result<groups::Layout> {
        let mut layout = self.reactions_layout()?;
        layout.upgrade = self.store.root.contacts.as_ref().and_then(|root| root.forwarding_upgrade.clone());
        Ok(layout)
    }

    pub fn reading_layout(&self) -> Result<groups::Layout> {
        let mut layout = self.scoped_identity_layout()?;
        layout.upgrade = self.store.root.contacts.as_ref().and_then(|r| r.reading_upgrade.clone());
        Ok(layout)
    }

    pub fn reading_summaries(&self, targets: &[Target], expanded: Option<Target>) -> Result<Vec<Option<Summary>>> {
        if targets.len() > usize::from(SLOTS) {
            return Err(Error::Bound("reading targets"));
        }
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        if !self.store.root.layout.reading() {
            return Ok(vec![None; targets.len()]);
        }
        self.read_groups(|work| targets.iter().map(|&target| {
            let slot = match work.reading_find(target) {
                Ok(slot) => slot,
                Err(Error::OwnerMismatch | Error::HistoryUnavailable) => None,
                Err(err) => return Err(err),
            };
            Ok(slot.and_then(|(_, slot)| (!slot.exhausted).then(|| {
                let mut summary = slot.summary(target);
                if expanded != Some(target) {
                    summary.exact.clear();
                    summary.first = None;
                    summary.overflow_last = None;
                    summary.anchor = None;
                }
                summary
            })))
        }).collect())
    }

    pub fn reading_point(&self, target: Target, binding: u64, point: Point) -> Result<Option<HistoryCursor>> {
        self.read_groups(|work| {
            let (_, slot) = work.reading_find(target)?.ok_or(Error::HistoryUnavailable)?;
            if slot.binding != binding {
                return Err(Error::Conflict);
            }
            work.reading_check_point(target, point)
        })
    }
}
