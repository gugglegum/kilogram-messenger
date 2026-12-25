//! Causal history over immutable authenticated rows. No wire/native runtime adapter.
use super::history_cursor::{self as cursor, Position};
use super::history_types::*;
use super::*;

// A cached link is only an authenticated, structurally valid v5 text binding.
// Always recheck the caller's view, source, authority, receipt and lane edges.
// Other payloads need their full typed validation, including file descriptors.
pub(super) fn text_link(raw: &[u8]) -> Option<Binding> {
    if raw.first() != Some(&5) {
        return None;
    }
    let projection = ProjectionValue::decode(raw).ok()?;
    let binding = Binding::decode(&projection.binding).ok()?;
    match binding.kind {
        1 | 2 if projection.text.is_empty() => Some(binding),
        3 => Some(binding),
        _ => None,
    }
}

#[cfg(test)]
#[path = "history_cache_tests.rs"]
mod cache_tests;
#[cfg(test)]
#[path = "history_profile.rs"]
mod profiling;
#[cfg(test)]
#[path = "history_scale.rs"]
mod scale;
#[cfg(test)]
#[path = "history_tail_tests.rs"]
mod tail_tests;
#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
#[path = "history_writer.rs"]
mod writer;
pub(super) use writer::protocol2;

#[derive(Clone, Debug)]
pub struct HistoryPage {
    pub reading_points: Vec<reading::DirectPoint>,
    pub view: Id,
    pub frontiers: [u64; 2],
    pub finished: bool,
    pub cursor: HistoryCursor,
    pub items: Vec<HistoryRow>,
    pub stats: HistoryReadStats,
}

pub struct HistoryPosition {
    pub context: Id,
    pub view: Id,
    pub frontiers: [u64; 2],
    pub next: [u64; 2],
    pub cursor: HistoryCursor,
    #[cfg(test)]
    stats: HistoryReadStats,
}

pub(super) fn identity_key(c: u8) -> Result<Key> {
    Key::hash(
        c,
        Namespace::Control,
        *blake3::hash(b"kg:history2:scope-key\0").as_bytes(),
    )
}
pub(super) fn heads_key(c: u8) -> Result<Key> {
    Key::hash(
        c,
        Namespace::Current,
        *blake3::hash(b"kg:history2:heads-key\0").as_bytes(),
    )
}
pub(super) fn lane(c: u8, role: u8, n: u64) -> Result<Key> {
    let namespace = match role {
        0 => Namespace::LaneA,
        1 => Namespace::LaneB,
        _ => return Err(Error::Integrity("history lane role")),
    };
    Key::ordinal(c, namespace, n)
}
pub(super) fn receipt(c: u8, role: u8, n: u64) -> Result<Key> {
    let namespace = match role {
        0 => Namespace::ReceiptA,
        1 => Namespace::ReceiptB,
        _ => return Err(Error::Integrity("history receipt role")),
    };
    Key::ordinal(c, namespace, n)
}
fn id_value(raw: &[u8]) -> Result<Id> {
    raw.try_into()
        .map_err(|_| Error::Integrity("history Lane ID"))
}
pub(super) struct Candidate {
    pub row: HistoryRow,
    pub binding: Binding,
}
fn choose_candidate(candidates: &[Option<Candidate>; 2], next: [u64; 2]) -> Result<usize> {
    (0..2)
        .filter(|&role| {
            candidates[role].as_ref().is_some_and(|c| {
                c.binding
                    .parents
                    .iter()
                    .all(|p| p.ordinal < next[usize::from(p.role)])
            })
        })
        .min_by_key(|&role| candidates[role].as_ref().map(|c| c.row.id))
        .ok_or(Error::Integrity("history causal frontier blocked"))
}

impl IndexedDialogVault {
    pub fn initialize_history(
        &mut self,
        context: u8,
        expected: u64,
        commit_id: Id,
        init: HistoryInit,
    ) -> Result<CommitReport> {
        self.commit_history(context, expected, commit_id, HistoryOperation::Init(init))
    }
    pub fn commit_history(
        &mut self,
        context: u8,
        expected: u64,
        commit_id: Id,
        operation: HistoryOperation,
    ) -> Result<CommitReport> {
        self.component_writer()?;
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        if context > 1 {
            return Err(Error::Bound("history context"));
        }
        operation.check_bound()?;
        let view = if let HistoryOperation::Init(init) = &operation {
            Identity {
                incarnation: self.root.incarnation,
                init: init.clone(),
            }
            .view_id()?
        } else {
            let tx = self.vault.database.begin_read().map_err(db)?;
            let nodes = tx.open_table(NODES).map_err(db)?;
            let values = tx.open_table(VALUES).map_err(db)?;
            Work::new(&nodes, &values, &self.crypto, self.root.clone())
                .history_view(context)?
                .1
                .view
        };
        // Bound typed inputs before serialization. No caller-supplied digest is accepted.
        let raw = Zeroizing::new(
            postcard::to_allocvec(&(context, view, expected, &operation))
                .map_err(|_| Error::Bound("history commit codec"))?,
        );
        if raw.len() > MAX_PLAN {
            return Err(Error::Bound("history input plan"));
        }
        let digest = self.crypto.hash(0, b"history-commit-request/v1", &raw)?;
        let input_buffer_bound = raw.len() * 3 + 16384;
        self.commit_with(
            expected,
            commit_id,
            digest,
            CommitInput::History {
                context,
                operation: Box::new(operation),
            },
            input_buffer_bound,
        )
    }
    pub fn history_first(&mut self, context: u8, limit: usize) -> Result<HistoryPage> {
        self.history_read(context, None, limit)
    }
    pub fn history_page(
        &mut self,
        context: u8,
        cursor: &HistoryCursor,
        limit: usize,
    ) -> Result<HistoryPage> {
        self.history_read(context, Some(cursor), limit)
    }

    pub(in crate::vault::indexed_dialog) fn history_position(
        &self,
        context: u8,
        completed: Option<&HistoryCursor>,
    ) -> Result<HistoryPosition> {
        self.capture_history_position(context, completed, false)
    }

    pub(super) fn history_start(&self, context: u8) -> Result<HistoryPosition> {
        self.capture_history_position(context, None, true)
    }

    fn capture_history_position(
        &self,
        context: u8,
        completed: Option<&HistoryCursor>,
        from_start: bool,
    ) -> Result<HistoryPosition> {
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        self.root.context_id(context)?;
        let tx = self.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut work = Work::new(&nodes, &values, &self.crypto, self.root.clone());
        work.tree.enable_read_reuse();
        let (identity, heads) = work.history_view(context)?;
        let position = match completed {
            Some(cursor) => {
                cursor::authenticate(&self.crypto, &identity, cursor)?.follow(heads.frontiers)?
            }
            None if from_start => Position::start(heads.frontiers),
            None => Position { frontiers: heads.frontiers, next: heads.frontiers },
        };
        if work.history_gets > 3 {
            return Err(Error::Bound("history position read work"));
        }
        Ok(HistoryPosition {
            context: identity.init.scope.context,
            view: heads.view,
            frontiers: position.frontiers,
            next: position.next,
            cursor: cursor::seal(&self.crypto, &identity, &position)?,
            #[cfg(test)]
            stats: HistoryReadStats {
                point_gets: work.history_gets,
                nodes_read: work.tree.reads,
                values_read: work.values_read,
                ..Default::default()
            },
        })
    }

    fn history_read(
        &self,
        context: u8,
        supplied: Option<&HistoryCursor>,
        limit: usize,
    ) -> Result<HistoryPage> {
        self.history_read_bounded(context, supplied, limit, None)
    }
    pub(in crate::vault::indexed_dialog) fn history_read_bounded(
        &self,
        context: u8,
        supplied: Option<&HistoryCursor>,
        limit: usize,
        json_cap: Option<usize>,
    ) -> Result<HistoryPage> {
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        if !(1..=32).contains(&limit) {
            return Err(Error::Bound("history page limit"));
        }
        let tx = self.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut w = Work::new(&nodes, &values, &self.crypto, self.root.clone());
        w.checked_history_page(context, supplied, limit, json_cap, self.root.layout.reading())
    }
    pub fn history_point(&mut self, context: u8, event: Id) -> Result<Option<HistoryRow>> {
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        let tx = self.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut w = Work::new(&nodes, &values, &self.crypto, self.root.clone());
        w.exact_history_point(context, event)
    }
    pub fn history_request(
        &mut self,
        context: u8,
        request: [u8; 16],
    ) -> Result<Option<HistoryRequestOutcome>> {
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        let tx = self.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut w = Work::new(&nodes, &values, &self.crypto, self.root.clone());
        w.exact_history_request(context, request)
    }
}

impl<
    'a,
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
> Work<'a, N, V>
{
    fn hget(&mut self, key: Key) -> Result<Option<Vec<u8>>> {
        let reuse = if self.root.layout.is_contacts() && key.namespace.history_metadata() {
            ReadReuse::Metadata
        } else {
            ReadReuse::Transaction
        };
        self.history_get(key, reuse)
    }

    fn history_get(&mut self, key: Key, reuse: ReadReuse<'_>) -> Result<Option<Vec<u8>>> {
        self.history_gets += 1;
        #[cfg(test)]
        profile::get(self.profile_work, key.slot()? as u16, key.bytes);
        let value = profiled!(ValueGet, self.get_verified(key, reuse))?;
        if self.changed.is_empty() && self.tree.changed.is_empty() {
            self.history_buffer_peak = self.history_buffer_peak.max(self.buffer_bound_bytes());
        }
        Ok(value)
    }
    fn hrequired(&mut self, key: Key) -> Result<Vec<u8>> {
        self.hget(key)?
            .ok_or(Error::Integrity("history expected record missing"))
    }
    pub(super) fn checked_history_page(
        &mut self, context: u8, supplied: Option<&HistoryCursor>, limit: usize,
        json_cap: Option<usize>, reading: bool,
    ) -> Result<HistoryPage> {
        if !(1..=32).contains(&limit) { return Err(Error::Bound("history page limit")); }
        let w = self;
        w.tree.enable_read_reuse();
        let (identity, heads) = w.history_view(context)?;
        let mut position = if let Some(supplied) = supplied {
            cursor::authenticate(&w.crypto, &identity, supplied)?
        } else {
            Position::start(heads.frontiers)
        };
        for role in 0..2 {
            if position.next[role] == 0 || position.next[role] > position.frontiers[role] {
                return Err(Error::InvalidCursor);
            }
            if position.frontiers[role] > heads.frontiers[role] {
                return Err(Error::SnapshotUnavailable);
            }
        }
        let mut candidates: [Option<Candidate>; 2] = [None, None];
        let mut stats = HistoryReadStats::default();
        for (role, candidate) in candidates.iter_mut().enumerate() {
            if position.next[role] < position.frontiers[role] {
                *candidate = Some(w.history_candidate(
                    context,
                    role as u8,
                    position.next[role],
                    &heads.view,
                    position.frontiers,
                )?);
                stats.candidate_loads += 1;
                #[cfg(test)]
                {
                    stats.first_candidate[role] = Some(position.next[role]);
                }
            }
        }
        stats.max_candidates = candidates.iter().flatten().count();
        let mut items = Vec::with_capacity(limit);
        let mut reading_points = Vec::new();
        // Covers cursor/view/frontiers and all envelope fields, including maximum integers.
        let mut json_bytes = 1024;
        while items.len() < limit && position.next != position.frontiers {
            let selected = choose_candidate(&candidates, position.next)?;
            if let Some(cap) = json_cap {
                let row = &candidates[selected]
                    .as_ref()
                    .ok_or(Error::Integrity("history candidate missing"))?
                    .row;
                let bytes = super::history_codec::row_json_bytes(row)? + 1
                    + if reading { 512 } else { 0 };
                if json_bytes + bytes > cap {
                    break;
                }
                json_bytes += bytes;
            }
            let candidate = candidates[selected]
                .take()
                .ok_or(Error::Integrity("history candidate missing"))?;
            if reading && !candidate.row.revision {
                reading_points.push(reading::DirectPoint {
                    event: candidate.row.id,
                    role: selected as u8,
                    before: position.next,
                });
            }
            items.push(candidate.row);
            position.next[selected] = position.next[selected]
                .checked_add(1)
                .ok_or(Error::Bound("history ordinal overflow"))?;
            if position.next[selected] < position.frontiers[selected] {
                candidates[selected] = Some(w.history_candidate(
                    context,
                    selected as u8,
                    position.next[selected],
                    &heads.view,
                    position.frontiers,
                )?);
                stats.candidate_loads += 1;
            }
            stats.max_candidates = stats
                .max_candidates
                .max(candidates.iter().flatten().count());
        }
        // Mode selection uses already validated root cardinality, with no hidden read.
        let point_bound = if w.history2_bound_view(context)? {
            40 * (limit as u64 + 2) + 3
        } else {
            8 * (limit as u64 + 2) + 2
        };
        stats.point_gets = w.history_gets;
        stats.nodes_read = w.tree.reads;
        stats.values_read = w.values_read;
        stats.returned_payload_bytes = items.iter().map(|r| r.text.len()).sum();
        stats.app_buffer_bound_bytes =
            (w.history_buffer_peak + 1024 * 1024 + stats.returned_payload_bytes + 16384) as u64;
        if stats.max_candidates > 2 || stats.point_gets > point_bound {
            return Err(Error::Bound("history read work"));
        }
        let page = HistoryPage {
            view: heads.view,
            frontiers: position.frontiers,
            finished: position.next == position.frontiers,
            cursor: cursor::seal(&w.crypto, &identity, &position)?,
            items,
            reading_points,
            stats,
        };
        // No advanced cursor escapes before both actual response encodings fit.
        profiled!(Cbor, page.encode_cbor())?;
        profiled!(Json, page.encode_json())?;
        if json_cap.is_some_and(|cap| page.encode_json().map_or(true, |raw| raw.len() > cap)) {
            return Err(Error::Bound("runtime history response"));
        }
        Ok(page)
    }

    pub(super) fn history_view(&mut self, c: u8) -> Result<(Identity, Heads)> {
        let a = self.hget(identity_key(c)?)?;
        let b = self.hget(heads_key(c)?)?;
        let (a, b) = match (a, b) {
            (Some(a), Some(b)) => (a, b),
            (None, None) => return Err(Error::HistoryUnavailable),
            _ => return Err(Error::Integrity("partial history view")),
        };
        let identity = Identity::decode(&a)?;
        let heads = Heads::decode(&b)?;
        if identity.incarnation != self.root.incarnation
            || identity.init.scope.context != self.root.context_id(c)?
            || identity.view_id()? != heads.view
            || self.root.roots[identity_key(c)?.slot()?].count
                != self.history2_control_count(c, &identity.init)?
            || self.root.roots[heads_key(c)?.slot()?].count != 1
        {
            return Err(Error::Integrity("history persisted scope/view"));
        }
        for role in 0..2 {
            let count = self.root.roots[lane(c, role as u8, 0)?.slot()?].count;
            if match heads.tails[role] {
                None => heads.frontiers[role] != 1 || count != 0,
                Some(_) => count != heads.frontiers[role],
            } {
                return Err(Error::Integrity("history heads/count"));
            }
        }
        if (heads.tails[1].is_some() && heads.tails[0].is_none())
            || (heads.frontiers.iter().any(|n| *n > 1) && heads.tails.contains(&None))
        {
            return Err(Error::Integrity("history genesis shape"));
        }
        Ok((identity, heads))
    }
    pub(super) fn history_projection(
        &mut self,
        c: u8,
        id: Id,
        view: &Id,
    ) -> Result<Option<(Binding, HistoryBody)>> {
        self.projection_for(c, id, view, false)?
            .map(|(binding, body)| {
                Ok((binding, body.ok_or(Error::Integrity("history body required"))?))
            })
            .transpose()
    }

    fn history_structure(&mut self, key: Key) -> Result<Option<VerifiedRead>> {
        self.history_gets += 1;
        #[cfg(test)]
        profile::get(self.profile_work, key.slot()? as u16, key.bytes);
        let value = profiled!(ValueGet, self.read_verified(key, ReadReuse::Structure))?;
        if self.changed.is_empty() && self.tree.changed.is_empty() {
            self.history_buffer_peak = self.history_buffer_peak.max(self.buffer_bound_bytes());
        }
        Ok(value)
    }

    // A single read-only traversal often encounters the same event as tail,
    // predecessor and parent. Share its source check only inside that traversal.
    // The caller still checks each edge against its own lane and frontier.
    pub(super) fn with_checked_links<T>(&mut self, read: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        // A nested point/parent read belongs to the same Work. A write
        // invalidates all links in change_value, including the outer ones.
        if self.checked_links.is_some() {
            return read(self);
        }
        self.checked_links = Some(Vec::new());
        let result = read(self);
        self.checked_links = None;
        result
    }

    fn projection_for(
        &mut self,
        c: u8,
        id: Id,
        view: &Id,
        link_only: bool,
    ) -> Result<Option<(Binding, Option<HistoryBody>)>> {
        // A text link has already passed projection decoding and source
        // correspondence in this read-only traversal. Writes clear the list.
        // Never answer a body request from a structural result.
        if link_only && let Some((_, _, binding)) = self.checked_links.as_ref()
            .and_then(|links| links.iter().find(|(context, event, binding)| {
                *context == c && *event == id && binding.view == *view
            }))
        {
            return Ok(Some((binding.clone(), None)));
        }
        let key = Key::hash(c, Namespace::Projection, id)?;
        let value = if link_only {
            self.history_structure(key)?
        } else {
            self.hget(key)?.map(VerifiedRead::Bytes)
        };
        let (binding, body) = match value {
            None => return Ok(None),
            Some(VerifiedRead::Bytes(raw)) => {
                let (binding, body) = self.decode_projection(&raw)?;
                (binding, Some(body))
            }
            Some(VerifiedRead::Structure(checked_envelopes::Shape::Text(binding))) => (binding, None),
            Some(VerifiedRead::Structure(_)) => return Err(Error::Integrity("projection shape")),
        };
        if binding.view != *view {
            return Err(Error::Integrity("history projection view/kind"));
        }
        if self.history2_bound_view(c)? {
            let source = self.hrequired(Key::hash(c, Namespace::Event, id)?)?;
            // Only reuse source correspondence. A full projection above
            // always decodes and validates its body, also after a link hit.
            let text_link = matches!(binding.kind, 1..=3);
            if text_link && self.checked_links.as_ref().is_some_and(|links| {
                links.iter().any(|(context, event, link)| {
                    *context == c && *event == id && link == &binding
                })
            }) {
                return Ok(Some((binding, body)));
            }
            self.history2_source_check(c, id, &binding, &source)?;
            if text_link && let Some(links) = &mut self.checked_links && links.len() < 8 {
                links.push((c, id, binding.clone()));
            }
        }
        Ok(Some((binding, body)))
    }

    fn decode_projection(&self, raw: &[u8]) -> Result<(Binding, HistoryBody)> {
        use kilogram_protocol::replies_v1 as replies;
        let (projection, revision, reply, reaction) = ProjectionValue::decode_fields(raw)?;
        let binding = Binding::decode(&projection.binding)?;
        if !kilogram_protocol::ordered_dialog_v2::is_user_event(binding.kind) && !projection.text.is_empty()
            || (binding.kind == 4) != projection.attachment.is_some()
            || (binding.kind == 4 && !self.root.layout.supports_attachments())
            || replies::is_revision_kind(binding.kind) != revision.is_some()
            || revision.is_some() && !self.root.layout.supports_revisions()
            || (binding.kind == kilogram_protocol::reactions_v1::DIRECT_KIND) != reaction.is_some()
            || reaction.is_some() && !self.root.layout.reactions()
            || (binding.kind == replies::DIRECT_KIND) != reply.is_some()
            || matches!(binding.kind, replies::DIRECT_KIND | replies::DIRECT_REVISION_KIND) && !self.root.layout.replies()
        {
            return Err(Error::Integrity("history projection view/kind"));
        }
        let body = match (projection.attachment, revision, reply, reaction) {
            (_, _, _, Some(reaction)) => HistoryBody::Reaction(reaction),
            (Some(attachment), _, _, _) => HistoryBody::File(attachment),
            (_, Some(revision), _, _) if binding.kind == replies::DIRECT_REVISION_KIND => HistoryBody::ReplyRevision(revision),
            (_, Some(revision), _, _) => HistoryBody::Revision(revision),
            (_, _, Some(reply), _) => HistoryBody::Reply(reply),
            _ => HistoryBody::Text(projection.text),
        };
        Ok((binding, body))
    }

    pub(super) fn reading_direct_cursor(&mut self, c: u8, point: reading::DirectPoint) -> Result<HistoryCursor> {
        self.reading_direct_position(c, point, false)
    }

    pub(super) fn reading_direct_cursor_to_end(&mut self, c: u8, point: reading::DirectPoint) -> Result<HistoryCursor> {
        self.reading_direct_position(c, point, true)
    }

    fn reading_direct_position(&mut self, c: u8, point: reading::DirectPoint, to_end: bool) -> Result<HistoryCursor> {
        let (identity, heads) = self.history_view(c)?;
        let role = usize::from(point.role);
        if role >= 2 || point.before.contains(&0) {
            return Err(Error::InvalidCursor);
        }
        let mut after = point.before;
        after[role] = after[role].checked_add(1).ok_or(Error::InvalidCursor)?;
        if after.into_iter().zip(heads.frontiers).any(|(required, current)| required > current) {
            return Err(Error::SnapshotUnavailable);
        }
        let candidate = self.history_candidate(c, point.role, point.before[role], &heads.view, after)?;
        if candidate.row.id != point.event || candidate.row.revision
            || !kilogram_protocol::ordered_dialog_v2::is_user_event(candidate.binding.kind)
            || !candidate.binding.parents.iter().all(|parent| parent.ordinal < point.before[usize::from(parent.role)])
        {
            return Err(Error::InvalidCursor);
        }
        let frontiers = if to_end { heads.frontiers } else { after };
        cursor::seal(&self.crypto, &identity, &Position { frontiers, next: point.before })
    }

    pub(super) fn exact_history_request(
        &mut self,
        context: u8,
        request: [u8; 16],
    ) -> Result<Option<HistoryRequestOutcome>> {
        let (_, heads) = self.history_view(context)?;
        let Some((record, _)) = self.history_request_record(context, request, &heads.view)? else {
            return Ok(None);
        };
        Ok(Some(HistoryRequestOutcome {
            queue_sequence: record.queue,
            event: record.event,
        }))
    }

    // Parent admission uses the same source, lane and causal checks as a
    // rendered point. A verified text link does not require the text itself.
    pub(super) fn history_has_parent(&mut self, c: u8, event: Id) -> Result<bool> {
        self.with_checked_links(|w| w.check_history_parent(c, event))
    }

    fn check_history_parent(&mut self, c: u8, event: Id) -> Result<bool> {
        let (_, heads) = self.history_view(c)?;
        let Some((binding, _)) = self.projection_for(c, event, &heads.view, true)? else {
            if self.hget(Key::hash(c, Namespace::Event, event)?)?.is_some() {
                return Err(Error::Integrity("history orphan source"));
            }
            return Ok(false);
        };
        let (id, kind) = self.history_edge(c, binding.role, binding.ordinal, &heads)?;
        if id != event || kind != binding.kind {
            return Err(Error::Integrity("history point Lane mismatch"));
        }
        Ok(kilogram_protocol::ordered_dialog_v2::is_user_event(kind))
    }

    pub(super) fn exact_history_point(
        &mut self, context: u8, event: Id,
    ) -> Result<Option<HistoryRow>> {
        let (_, heads) = self.history_view(context)?;
        let Some((binding, _)) = self.history_projection(context, event, &heads.view)? else {
            if self.hget(Key::hash(context, Namespace::Event, event)?)?
                .is_some()
            {
                return Err(Error::Integrity("history orphan source"));
            }
            return Ok(None);
        };
        let candidate = self.history_candidate(
            context,
            binding.role,
            binding.ordinal,
            &heads.view,
            heads.frontiers,
        )?;
        if candidate.row.id != event {
            return Err(Error::Integrity("history point Lane mismatch"));
        }
        Ok(kilogram_protocol::ordered_dialog_v2::is_user_event(binding.kind).then_some(candidate.row))
    }

    pub(super) fn history_file(&mut self, c: u8, id: Id) -> Result<Option<HistoryAttachment>> {
        let (_, heads) = self.history_view(c)?;
        let Some((binding, HistoryBody::File(file))) = self.history_projection(c, id, &heads.view)? else {
            return Ok(None);
        };
        if self.history_candidate(c, binding.role, binding.ordinal, &heads.view, heads.frontiers)?.row.id != id {
            return Err(Error::Integrity("file history Lane correspondence"));
        }
        Ok(Some(file))
    }
    fn history_candidate(
        &mut self,
        c: u8,
        role: u8,
        n: u64,
        view: &Id,
        frontiers: [u64; 2],
    ) -> Result<Candidate> {
        let (id, binding, body) = self.check_candidate(c, role, n, view, frontiers, false)?;
        self.render_candidate(c, id, binding, body.ok_or(Error::Integrity("candidate body required"))?)
    }

    fn history_edge(
        &mut self,
        c: u8,
        role: u8,
        n: u64,
        heads: &Heads,
    ) -> Result<(Id, u8)> {
        let (id, binding, body) =
            self.check_candidate(c, role, n, &heads.view, heads.frontiers, true)?;
        let kind = binding.kind;
        if let Some(body) = body {
            self.render_candidate(c, id, binding, body)?;
        }
        Ok((id, kind))
    }

    fn check_candidate(
        &mut self,
        c: u8,
        role: u8,
        n: u64,
        view: &Id,
        frontiers: [u64; 2],
        link_only: bool,
    ) -> Result<(Id, Binding, Option<HistoryBody>)> {
        // Pages discard paths between candidates. A single inline text
        // checks overlapping tails and parents in one bounded Work. Keep
        // their proofs there until a staged change replaces the node.
        if !self.tree.pack_nodes {
            self.tree.clear_read_proofs();
        }
        if n >= frontiers[usize::from(role)] && n != 0 {
            return Err(Error::Integrity("history candidate frontier"));
        }
        let id = id_value(&self.hrequired(lane(c, role, n)?)?)?;
        let (binding, body) = self
            .projection_for(c, id, view, link_only)?
            .ok_or(Error::Integrity("history projection missing"))?;
        if binding.role != role || binding.ordinal != n {
            return Err(Error::Integrity("history candidate slot"));
        }
        if !self.history2_bound_view(c)? {
            let source = self.hrequired(Key::hash(c, Namespace::Event, id)?)?;
            binding.verify_source(id, &source)?;
        }
        if n > 0 && binding.previous != Some(id_value(&self.hrequired(lane(c, role, n - 1)?)?)?) {
            return Err(Error::Integrity("history previous Lane"));
        }
        for p in &binding.parents {
            if p.ordinal >= frontiers[usize::from(p.role)] || p.event == id {
                return Err(Error::Integrity("history parent frontier"));
            }
            let (parent, _) = self
                .projection_for(c, p.event, view, true)?
                .ok_or(Error::Integrity("history parent missing"))?;
            if !kilogram_protocol::ordered_dialog_v2::is_user_event(parent.kind)
                || parent.role != p.role
                || parent.ordinal != p.ordinal
                || id_value(&self.hrequired(lane(c, p.role, p.ordinal)?)?)? != p.event
            {
                return Err(Error::Integrity("history parent mapping"));
            }
        }
        Ok((id, binding, body))
    }

    fn render_candidate(
        &self,
        c: u8,
        id: Id,
        binding: Binding,
        body: HistoryBody,
    ) -> Result<Candidate> {
        let role = binding.role;
        let n = binding.ordinal;
        let (text, attachment, reply) = match body {
            HistoryBody::Text(text) => (text, None, None),
            HistoryBody::File(file) => {
                let event = file.event(self.root.context_id(c)?)?;
                let descriptor = event.descriptor;
                (String::new(), Some(HistoryAttachmentView {
                    attachment: descriptor.attachment_id,
                    name: descriptor.metadata.name().to_owned(),
                    size: descriptor.metadata.size(),
                }), None)
            }
            HistoryBody::Revision(_) | HistoryBody::ReplyRevision(_) | HistoryBody::Reaction(_) => (String::new(), None, None),
            HistoryBody::Reply(reply) => {
                let reply = reply.reply()?;
                (reply.body, None, Some(reply.target))
            }
        };
        let row = HistoryRow {
            id,
            role,
            ordinal: n,
            sequence: binding.sequence,
            request: binding.request,
            text,
            attachment,
            revision: kilogram_protocol::replies_v1::is_revision_kind(binding.kind) || binding.kind == kilogram_protocol::reactions_v1::DIRECT_KIND,
            reply,
        };
        Ok(Candidate { row, binding })
    }
    pub(super) fn history_request_record(
        &mut self,
        c: u8,
        request: [u8; 16],
        view: &Id,
    ) -> Result<Option<(RequestRecord, HistoryBody)>> {
        self.history_request_with_text(c, request, view, None)
    }

    fn history_request_with_text(
        &mut self,
        c: u8,
        request: [u8; 16],
        view: &Id,
        expected_text: Option<&str>,
    ) -> Result<Option<(RequestRecord, HistoryBody)>> {
        let Some(raw) = self.hget(Key::request(c, request)?)? else {
            return Ok(None);
        };
        let record = RequestRecord::decode(&raw)?;
        if record.request != request {
            return Err(Error::Integrity("history request key"));
        }
        let body = if let Some(event) = record.event {
            let (binding, body) = self
                .history_projection(c, event, view)?
                .ok_or(Error::Integrity("history request Event"))?;
            let identity = Identity::decode(&self.hrequired(identity_key(c)?)?)?;
            if binding.kind != record.kind
                || binding.request != request
                || binding.role != identity.init.own_role
                || id_value(&self.hrequired(lane(c, binding.role, binding.ordinal)?)?)? != event
            {
                return Err(Error::Integrity("history materialized request"));
            }
            binding.verify_source(
                event,
                &self.hrequired(Key::hash(c, Namespace::Event, event)?)?,
            )?;
            body
        } else if record.kind == kilogram_protocol::reactions_v1::DIRECT_KIND
            && let Some(outcome) = self.reaction_outcome(request)?
            && outcome.state == super::reactions::RequestState::Retired
        {
            HistoryBody::Reaction(HistoryReaction::from_intent(&outcome.command.intent)?)
        } else if kilogram_protocol::replies_v1::is_revision_kind(record.kind)
            && let Some(terminal) = self.terminal_revision(c, request)?
        {
            if record.kind == kilogram_protocol::replies_v1::DIRECT_REVISION_KIND {
                HistoryBody::ReplyRevision(terminal)
            } else {
                HistoryBody::Revision(terminal)
            }
        } else if record.kind == kilogram_protocol::replies_v1::DIRECT_KIND
            && let Some(terminal) = self.terminal_reply(c, request)?
        {
            HistoryBody::Reply(terminal)
        } else {
            let mut handle = [0; 32];
            handle[..16].copy_from_slice(&request);
            let key = Key::ordinal(c, Namespace::Queue, record.queue)?;
            let raw = if let Some(text) = expected_text && record.kind == 3 {
                let ticket = Zeroizing::new(credits::queued_bytes(handle, text.as_bytes().to_vec()));
                self.history_get(key, ReadReuse::QueueCandidate(&ticket))?
                    .ok_or(Error::Integrity("history expected record missing"))?
            } else {
                self.hrequired(key)?
            };
            let (id, body) = credits::history_ticket(&raw, 1)?;
            if id != handle {
                return Err(Error::Integrity("history Queue request"));
            }
            if record.kind == 4 && self.root.layout.supports_attachments() {
                HistoryBody::File(HistoryAttachment::from_bytes(body)?)
            } else if record.kind == kilogram_protocol::revisions_v1::DIRECT_KIND && self.root.layout.supports_revisions() {
                HistoryBody::Revision(HistoryRevision::from_bytes(body)?)
            } else if record.kind == kilogram_protocol::replies_v1::DIRECT_KIND && self.root.layout.replies() {
                HistoryBody::Reply(HistoryReply::from_bytes(body)?)
            } else if record.kind == kilogram_protocol::replies_v1::DIRECT_REVISION_KIND && self.root.layout.replies() {
                HistoryBody::ReplyRevision(HistoryRevision::from_bytes(body)?)
            } else if record.kind == kilogram_protocol::reactions_v1::DIRECT_KIND && self.root.layout.reactions() {
                HistoryBody::Reaction(HistoryReaction::from_bytes(body)?)
            } else if record.kind == 3 {
                HistoryBody::Text(String::from_utf8(body).map_err(|_| Error::Integrity("history Queue text"))?)
            } else {
                return Err(Error::Integrity("history Queue kind"));
            }
        };
        if body.kind() != record.kind || body.digest(self.root.context_id(c)?)? != record.body_hash {
            return Err(Error::Integrity("history request body"));
        }
        Ok(Some((record, body)))
    }
    pub(in crate::vault::indexed_dialog) fn runtime_request(
        &mut self,
        c: u8,
        request: [u8; 16],
    ) -> Result<Option<(HistoryRequestOutcome, HistoryBody)>> {
        let context = self.root.context_id(c)?;
        let request_key = Key::request(c, request)?;
        let global = if self.root.layout.is_contacts() {
            let mut key = request_key;
            key.namespace = Namespace::GlobalRequest;
            self.hget(key)?.as_deref().map(decode_global_request).transpose()?
        } else {
            None
        };
        if let Some(binding) = global {
            if binding.context != context || binding.incarnation != self.root.scoped_incarnation(c)?
                || binding.kind == scoped_contacts::PAIR_REQUEST_KIND
            {
                return Err(Error::Conflict);
            }
        } else if self.hget(request_key)?.is_none() {
            // A confirmed card can open its primary lane while the standby is
            // still negotiating its first epoch. Absence of both indexes is
            // already authenticated and needs no history view.
            return Ok(None);
        }
        let (_, heads) = self.history_view(c)?;
        let value = self.history_request_record(c, request, &heads.view)?;
        if let Some(binding) = global
            && value.as_ref().is_none_or(|(record, _)| binding.kind != record.kind || binding.digest != record.body_hash)
        {
            return Err(Error::Integrity("global/context request correspondence"));
        }
        Ok(value).map(|value| {
            value.map(|(record, body)| {
                (
                    HistoryRequestOutcome {
                        queue_sequence: record.queue,
                        event: record.event,
                    },
                    body,
                )
            })
        })
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct GlobalRequestBinding {
    pub context: Id,
    pub incarnation: Option<Id>,
    pub device_revision: Option<u64>,
    pub recovery_epoch: Option<Id>,
    pub kind: u8,
    pub digest: Id,
}

impl GlobalRequestBinding {
    pub fn encode(self) -> Vec<u8> {
        let mut bytes = match (self.incarnation, self.device_revision) {
            (Some(_), Some(_)) if self.recovery_epoch.is_some() => vec![4, self.kind],
            (Some(_), Some(_)) => vec![3, self.kind],
            (Some(_), None) => vec![2, self.kind],
            (None, _) if self.kind == 3 => Vec::new(),
            (None, _) => vec![1, self.kind],
        };
        bytes.extend(self.context);
        if let Some(incarnation) = self.incarnation {
            bytes.extend(incarnation);
            if let Some(revision) = self.device_revision {
                bytes.extend(revision.to_be_bytes());
            }
        }
        if let Some(epoch) = self.recovery_epoch {
            bytes.extend(epoch);
        }
        bytes.extend(self.digest);
        bytes
    }
}

pub(super) fn decode_global_request(raw: &[u8]) -> Result<GlobalRequestBinding> {
    let mut reader = Reader::new(raw);
    let (version, kind) = if raw.len() == 64 {
        (0, 3)
    } else {
        let version = reader.byte()?;
        let kind = reader.byte()?;
        if !matches!(version, 1..=4)
            || !(matches!(kind, kilogram_protocol::attachments_v1::FILE_KIND | kilogram_protocol::revisions_v1::DIRECT_KIND
                | kilogram_protocol::replies_v1::DIRECT_KIND | kilogram_protocol::replies_v1::DIRECT_REVISION_KIND | kilogram_protocol::reactions_v1::DIRECT_KIND)
                || version >= 2 && kind == 3
                || version == 2 && kind == scoped_contacts::PAIR_REQUEST_KIND)
        {
            return Err(Error::Integrity("global request version/kind"));
        }
        (version, kind)
    };
    let context = reader.id()?;
    let incarnation = if version >= 2 { Some(reader.id()?) } else { None };
    let device_revision = if version >= 3 { Some(reader.u64()?) } else { None };
    let recovery_epoch = if version == 4 { Some(reader.id()?) } else { None };
    if device_revision == Some(0) || recovery_epoch == Some([0; 32]) {
        return Err(Error::Integrity("global request scoped device revision"));
    }
    let digest = reader.id()?;
    reader.end()?;
    Ok(GlobalRequestBinding { context, incarnation, device_revision, recovery_epoch, kind, digest })
}
