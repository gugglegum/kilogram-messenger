//! Private lowering; the public API cannot construct this plan or its credit refs.
use super::*;
use kilogram_protocol::ordered_dialog_v2::is_user_event;
#[path = "history_protocol2.rs"]
pub mod protocol2;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Purpose {
    Init,
    Genesis,
    Text,
    Queue,
    Pending,
    Capture,
    Repair,
    Ack,
}
#[derive(Clone)]
enum Origin {
    Genesis,
    Local { queue: u64, handle: Id },
    Peer,
}
#[derive(Clone)]
struct RowClaim {
    event: Id,
    role: u8,
    ordinal: u64,
    origin: Origin,
    refs: Vec<Key>,
}
#[derive(Clone)]
struct Plan {
    protocol2: bool,
    context: u8,
    purpose: Purpose,
    puts: BTreeMap<Key, Vec<u8>>,
    allowed: BTreeSet<Key>,
    rows: Vec<RowClaim>,
    credits: Vec<CreditAction>,
    reading_view: Option<Id>,
    reading_points: Vec<reading::DirectPoint>,
}
impl Plan {
    fn new(context: u8, purpose: Purpose) -> Self {
        Self {
            protocol2: false,
            context,
            purpose,
            puts: BTreeMap::new(),
            allowed: BTreeSet::new(),
            rows: Vec::new(),
            credits: Vec::new(),
            reading_view: None,
            reading_points: Vec::new(),
        }
    }
    fn put(&mut self, key: Key, value: Vec<u8>) -> Result<()> {
        if self.puts.get(&key).is_some_and(|old| *old != value) {
            return Err(Error::Conflict);
        }
        self.allowed.insert(key);
        self.puts.insert(key, value);
        Ok(())
    }
}
fn credit_context(action: &CreditAction) -> u8 {
    match action {
        CreditAction::Queue { context, .. }
        | CreditAction::QueueFile { context, .. }
        | CreditAction::QueueRevision { context, .. }
        | CreditAction::QueueReaction { context, .. }
        | CreditAction::QueueReply { context, .. }
        | CreditAction::Grant { context, .. }
        | CreditAction::CancelGrant { context, .. }
        | CreditAction::Refill { context, .. }
        | CreditAction::Pending { context, .. }
        | CreditAction::Materialize { context, .. }
        | CreditAction::Readable { context, .. }
        | CreditAction::Acknowledge { context, .. }
        | CreditAction::CapturePending { context, .. } => *context,
    }
}
fn refs(action: &CreditAction) -> &[Key] {
    match action {
        CreditAction::Materialize { records, .. }
        | CreditAction::Readable { records, .. }
        | CreditAction::Acknowledge { records, .. } => records,
        _ => &[],
    }
}
fn add_auth(plan: &mut Plan, auth: &HistoryAuth) -> Result<Key> {
    auth.check_bound()?;
    let key = Key::hash(plan.context, Namespace::Auth, auth.id)?;
    plan.put(key, auth.bytes.clone())?;
    Ok(key)
}
fn add_capture(plan: &mut Plan, ordinal: u64, event: Id, capture: HistoryCapture) -> Result<()> {
    add_auth(plan, &capture.original)?;
    add_auth(plan, &capture.admission)?;
    plan.credits.push(CreditAction::CapturePending {
        context: plan.context,
        ordinal,
        event,
        original_auth: capture.original.id,
        admission_auth: capture.admission.id,
    });
    Ok(())
}

impl<
    'a,
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
> Work<'a, N, V>
{
    #[cfg(test)]
    pub(crate) fn history_fixture_check(&mut self, c: u8) -> Result<()> {
        self.history_view(c).map(|_| ())
    }
    #[cfg(test)]
    pub(crate) fn history_fixture_apply(
        &mut self,
        c: u8,
        rows: Vec<PreparedReadable>,
    ) -> Result<()> {
        if rows.is_empty() || rows.len() > 128 {
            return Err(Error::Bound("history fixture batch"));
        }
        for row in rows {
            row.check_bound()?;
            let (identity, _) = self.history_view(c)?;
            if row.role != identity.init.own_role {
                self.history_apply(
                    c,
                    HistoryOperation::AcceptPending(HistoryPending {
                        scope: row.scope.clone(),
                        format: row.format,
                        ordinal: row.ordinal,
                        source: row.source.clone(),
                        head: false,
                        grant: None,
                        capture: None,
                    }),
                )?;
            }
            let event = row.event_id()?;
            let old = self.hrequired(Key::hash(c, Namespace::Native, [0; 32])?)?;
            let mut after_blob = vec![0x4e; 256];
            after_blob[..32].copy_from_slice(&event);
            self.history_apply(
                c,
                HistoryOperation::TextBatch {
                    rows: vec![row],
                    native: HistoryNativeTransition {
                        before_hash: Some(*blake3::hash(&old).as_bytes()),
                        after_blob,
                        frame_ids: vec![event],
                    },
                },
            )?;
            let buffers = self.buffer_bound_bytes();
            self.history_buffer_peak = self.history_buffer_peak.max(buffers);
            if buffers + 3 * MAX_PLAN > 192 * 1024 * 1024 {
                return Err(Error::Bound("history fixture live buffers"));
            }
        }
        Ok(())
    }
    pub(crate) fn history_guard_generic(
        &mut self,
        mutations: &[Mutation],
        actions: &[CreditAction],
    ) -> Result<()> {
        let mut keys = Vec::new();
        let mut touched = BTreeSet::new();
        for m in mutations {
            let key = match m {
                Mutation::Put { key, .. } | Mutation::Retire { key, .. } => *key,
            };
            if key == identity_key(key.context)? || key == heads_key(key.context)? {
                return Err(Error::Bound("reserved history key"));
            }
            keys.push(key);
        }
        for action in actions {
            let c = credit_context(action);
            self.root.context_id(c)?;
            touched.insert(c);
            keys.extend(refs(action));
            if let CreditAction::CapturePending {
                original_auth,
                admission_auth,
                ..
            } = action
            {
                keys.extend([
                    Key::hash(c, Namespace::Auth, *original_auth)?,
                    Key::hash(c, Namespace::Auth, *admission_auth)?,
                ]);
            }
        }
        for key in keys {
            let slot = key.slot()?;
            touched.insert(key.context);
            if key.namespace.global()
                && let Some(leaf) = self
                    .tree
                    .find(slot as u16, self.root.roots[slot], key.bytes)?
            {
                let tree::Body::Leaf { owner, .. } = leaf.body else {
                    return Err(Error::Integrity("Author leaf"));
                };
                if owner > 1 {
                    return Err(Error::Integrity("Author owner"));
                }
                self.hrequired(key)?;
                // Raw S1 cross-owner reads retain their semantics; fencing includes
                // the authenticated owner even when key.context names another C.
                touched.insert(owner);
            }
        }
        for c in touched {
            if self.hget(identity_key(c)?)?.is_some() || self.hget(heads_key(c)?)?.is_some() {
                return Err(Error::Bound("managed history writer required"));
            }
        }
        Ok(())
    }
    pub(crate) fn history_check_retry(
        &mut self,
        c: u8,
        operation: &HistoryOperation,
    ) -> Result<()> {
        self.history2_guard_old(c, operation)?;
        if matches!(operation, HistoryOperation::Init(_)) {
            match self.history_view(c) {
                Ok((identity, heads)) => self.history_coherent(c, &identity, &heads),
                Err(Error::HistoryUnavailable) => Ok(()),
                Err(e) => Err(e),
            }
        } else {
            self.history_view(c).map(|_| ())
        }
    }
    fn history_coherent(&mut self, c: u8, _identity: &Identity, heads: &Heads) -> Result<()> {
        let mut total = 0u64;
        for role in 0..2 {
            let key = lane(c, role as u8, 0)?;
            let slot = key.slot()?;
            total = total
                .checked_add(self.root.roots[slot].count)
                .ok_or(Error::Integrity("history count overflow"))?;
            if let Some(tail) = heads.tails[role] {
                let (genesis, kind) = self.history_edge(c, role as u8, 0, heads)?;
                if kind != role as u8 + 1 {
                    return Err(Error::Integrity("history genesis kind"));
                }
                let n = heads.frontiers[role] - 1;
                let last = if n == 0 {
                    genesis
                } else {
                    self.history_edge(c, role as u8, n, heads)?.0
                };
                if last != tail {
                    return Err(Error::Integrity("history tail source"));
                }
                let suffix = lane(c, role as u8, heads.frontiers[role])?;
                if !self
                    .tree
                    .range(slot as u16, self.root.roots[slot], suffix.bytes, 1)?
                    .is_empty()
                {
                    return Err(Error::Integrity("history Lane suffix"));
                }
            }
        }
        for ns in [Namespace::Event, Namespace::Projection] {
            if self.root.roots[Key::hash(c, ns, [0; 32])?.slot()?].count != total {
                return Err(Error::Integrity("history aggregate count"));
            }
        }
        let native_key = Key::hash(c, Namespace::Native, [0; 32])?;
        let native = match self.history_structure(native_key)? {
            None => None,
            Some(VerifiedRead::Bytes(raw)) => Some(raw.len()),
            Some(VerifiedRead::Structure(checked_envelopes::Shape::Native(len, _))) => Some(len),
            Some(VerifiedRead::Structure(_)) => return Err(Error::Integrity("Native shape")),
        };
        let awaiting_genesis = self.scoped_active_boundary(c)?
            .is_some_and(|epoch| heads.frontiers[0] == epoch.base[0]);
        let expected = u64::from(heads.tails[0].is_some() && !awaiting_genesis);
        if self.root.roots[native_key.slot()?].count != expected
            || match native {
                None => expected != 0,
                Some(len) => expected != 1 || len == 0 || len > 128 * 1024,
            }
        {
            return Err(Error::Integrity("history Native shape"));
        }
        Ok(())
    }
    fn history_fresh(&self, c: u8) -> Result<()> {
        self.root.context_id(c)?;
        if self.root.layout.is_contacts() {
            if let Some(slot) = scoped_contacts::ScopedSlot::from_tag(c) {
                let base = self.root.context_base(usize::from(c))?;
                let author = types::SCOPED_AUTHOR_BASE + usize::from(slot.ordinal());
                if self.root.roots[base..base + 21].iter().any(|s| *s != Summary::default())
                    || self.root.roots[author] != Summary::default()
                    || !self.root.ledger(c)?.is_pristine()
                {
                    return Err(Error::ExistingStateRequiresMigration);
                }
                return Ok(());
            }
            let owner = usize::from(c);
            let base = self.root.context_base(owner)?;
            let (used, reserved) = self.root.all_totals()?;
            let metadata = [base + 21, base + 22].into_iter().try_fold(
                (0u64, 0u64),
                |(used, reserved), slot| {
                    Ok::<_, Error>((
                        used.checked_add(self.root.roots[slot].used[owner])
                            .ok_or(Error::Bound("metadata used"))?,
                        reserved
                            .checked_add(self.root.roots[slot].reserved[owner])
                            .ok_or(Error::Bound("metadata reserve"))?,
                    ))
                },
            )?;
            if self.root.roots[base..base + 21]
                .iter()
                .any(|s| *s != Summary::default())
                || !self.root.ledger(c)?.is_pristine()
                || used[owner] != metadata.0
                || reserved[owner] != metadata.1
            {
                return Err(Error::ExistingStateRequiresMigration);
            }
            return Ok(());
        }
        let c = usize::from(c);
        let (used, reserved) = self.root.totals()?;
        // Runtime bootstrap precedes SID/history selection. Only its typed,
        // prepaid metadata may exist; all history/native/credit state is pristine.
        let runtime = self.root.layout == RootLayout::Runtime6;
        let end = if runtime { 21 } else { 24 };
        let metadata = if runtime {
            self.root.roots[c * 24 + 21].used[c]
                .checked_add(self.root.roots[22].used[c])
                .ok_or(Error::Integrity("runtime bootstrap accounting"))?
        } else {
            0
        };
        let metadata_reserved = if runtime {
            self.root.roots[c * 24 + 21].reserved[c]
                .checked_add(self.root.roots[22].reserved[c])
                .ok_or(Error::Integrity("runtime bootstrap reservation"))?
        } else {
            0
        };
        if self.root.roots[c * 24..c * 24 + end]
            .iter()
            .any(|s| *s != Summary::default())
            || self.root.roots[48..51]
                .iter()
                .any(|s| s.used[c] != 0 || s.reserved[c] != 0)
            || self.root.roots[51..]
                .iter()
                .any(|s| *s != Summary::default())
            || !self.root.ledger[c].is_pristine()
            || used[c] != metadata
            || reserved[c] != metadata_reserved
        {
            return Err(Error::ExistingStateRequiresMigration);
        }
        Ok(())
    }
    pub(crate) fn history_apply(&mut self, c: u8, operation: HistoryOperation) -> Result<()> {
        self.history2_guard_old(c, &operation)?;
        if let HistoryOperation::Init(init) = operation {
            if init.scope.context != self.root.context_id(c)? {
                return Err(Error::Conflict);
            }
            let identity = Identity {
                incarnation: self.root.incarnation,
                init,
            };
            match self.history_view(c) {
                Ok((stored, heads)) => {
                    self.history_coherent(c, &stored, &heads)?;
                    return if identity == stored {
                        Ok(())
                    } else {
                        Err(Error::Conflict)
                    };
                }
                Err(Error::HistoryUnavailable) => self.history_fresh(c)?,
                Err(e) => return Err(e),
            }
            let heads = Heads {
                view: identity.view_id()?,
                frontiers: [1, 1],
                tails: [None, None],
            };
            let mut plan = Plan::new(c, Purpose::Init);
            plan.reading_view = Some(heads.view);
            plan.put(identity_key(c)?, identity.encode()?)?;
            plan.put(heads_key(c)?, heads.encode())?;
            return self.history_execute(plan);
        }
        let (identity, heads) = self.history_view(c)?;
        let mut plan = match operation {
            HistoryOperation::Genesis { row, native } => {
                self.history_rows(c, &identity, heads, vec![row], native, true)?
            }
            HistoryOperation::TextBatch { rows, native } => {
                self.history_rows(c, &identity, heads, rows, native, false)?
            }
            HistoryOperation::QueueAccept { request, text } => {
                return self.history_enqueue(c, heads.view, request, HistoryBody::Text(text));
            }
            HistoryOperation::QueueAttachment { request, attachment } => {
                if !self.root.layout.supports_attachments() { return Err(Error::UnsupportedRuntimeProfile); }
                return self.history_enqueue(c, heads.view, request, HistoryBody::File(attachment));
            }
            HistoryOperation::QueueRevision { request, revision } => {
                if !self.root.layout.supports_revisions() { return Err(Error::UnsupportedRuntimeProfile); }
                return self.history_enqueue(c, heads.view, request, HistoryBody::Revision(revision));
            }
            HistoryOperation::QueueReply { request, reply } => {
                if !self.root.layout.replies() { return Err(Error::UnsupportedRuntimeProfile); }
                return self.history_enqueue(c, heads.view, request, HistoryBody::Reply(reply));
            }
            HistoryOperation::QueueReaction { request, reaction } => {
                if !self.root.layout.reactions() { return Err(Error::UnsupportedRuntimeProfile); }
                return self.history_enqueue(c, heads.view, request, HistoryBody::Reaction(reaction));
            }
            HistoryOperation::QueueReplyRevision { request, revision } => {
                if !self.root.layout.replies() { return Err(Error::UnsupportedRuntimeProfile); }
                return self.history_enqueue(c, heads.view, request, HistoryBody::ReplyRevision(revision));
            }
            HistoryOperation::AcceptPending(pending) => {
                if pending.scope != identity.init.scope {
                    return Err(Error::Conflict);
                }
                let id = source_id(pending.format, &pending.source)?;
                let peer = 1 - identity.init.own_role;
                if pending.ordinal < heads.frontiers[usize::from(peer)] {
                    let old = self.history_candidate(
                        c,
                        peer,
                        pending.ordinal,
                        &heads.view,
                        heads.frontiers,
                    )?;
                    let source = self.hrequired(Key::hash(c, Namespace::Event, old.row.id)?)?;
                    return if old.row.id == id && source == pending.source {
                        Ok(())
                    } else {
                        Err(Error::Conflict)
                    };
                }
                if pending.head && pending.ordinal != heads.frontiers[usize::from(peer)] {
                    return Err(Error::Conflict);
                }
                let mut p = Plan::new(c, Purpose::Pending);
                p.credits.push(CreditAction::Pending {
                    context: c,
                    ordinal: pending.ordinal,
                    event: id,
                    body: pending.source,
                    head: pending.head,
                    grant: pending.grant,
                });
                if let Some(capture) = pending.capture {
                    add_capture(&mut p, pending.ordinal, id, capture)?;
                }
                p
            }
            HistoryOperation::CapturePending {
                ordinal,
                event,
                capture,
            } => {
                let pending = credits::pending_view(&self.hrequired(Key::ordinal(
                    c,
                    Namespace::Pending,
                    ordinal,
                )?)?)?;
                if pending.event != event
                    || ordinal < heads.frontiers[usize::from(1 - identity.init.own_role)]
                {
                    return Err(Error::Conflict);
                }
                let mut p = Plan::new(c, Purpose::Capture);
                add_capture(&mut p, ordinal, event, capture)?;
                p
            }
            HistoryOperation::RepairCredit(repair) => {
                let mut p = Plan::new(c, Purpose::Repair);
                let action = match repair {
                    HistoryRepair::Grant { id, start, end } => {
                        if start < heads.frontiers[usize::from(1 - identity.init.own_role)] {
                            return Err(Error::Conflict);
                        }
                        CreditAction::Grant {
                            context: c,
                            id,
                            start,
                            end,
                        }
                    }
                    HistoryRepair::CancelGrant { id } => {
                        CreditAction::CancelGrant { context: c, id }
                    }
                    HistoryRepair::Refill { bytes } => CreditAction::Refill { context: c, bytes },
                };
                p.credits.push(action);
                p
            }
            HistoryOperation::Acknowledge {
                ordinal,
                event,
                auth,
            } => {
                let candidate = self.history_candidate(
                    c,
                    identity.init.own_role,
                    ordinal,
                    &heads.view,
                    heads.frontiers,
                )?;
                if ordinal == 0 || candidate.row.id != event {
                    return Err(Error::Conflict);
                }
                let receipt_key = receipt(c, identity.init.own_role, ordinal)?;
                let Some(debt) = self.hget(Key::ordinal(c, Namespace::Undelivered, ordinal)?)?
                else {
                    return if self.hrequired(receipt_key)? == event {
                        Ok(())
                    } else {
                        Err(Error::Conflict)
                    };
                };
                if credits::history_ticket(&debt, 3)?.0 != event {
                    return Err(Error::Conflict);
                }
                let mut p = Plan::new(c, Purpose::Ack);
                p.put(receipt_key, event.to_vec())?;
                let mut records = vec![receipt_key];
                for a in auth {
                    records.push(add_auth(&mut p, &a)?);
                }
                records.sort();
                records.dedup();
                p.credits.push(CreditAction::Acknowledge {
                    context: c,
                    ordinal,
                    event,
                    records,
                });
                p
            }
            HistoryOperation::Init(_) => return Err(Error::Bound("nested history init")),
        };
        // Always canonicalize refs before the private correspondence check.
        for claim in &mut plan.rows {
            claim.refs.sort();
            claim.refs.dedup();
        }
        self.history_execute(plan)
    }

    fn history_enqueue(&mut self, c: u8, view: Id, request: [u8; 16], body: HistoryBody) -> Result<()> {
        if let Some((_, old)) = self.history_request_record(c, request, &view)? {
            return if old == body { Ok(()) } else { Err(Error::Conflict) };
        }
        let sequence = self.root.generation;
        if self.hget(Key::ordinal(c, Namespace::Queue, sequence)?)?.is_some() {
            return Err(Error::Conflict);
        }
        let record = RequestRecord {
            queue: sequence,
            request,
            body_hash: body.digest(self.root.context_id(c)?)?,
            event: None,
            kind: body.kind(),
        };
        let mut plan = Plan::new(c, Purpose::Queue);
        plan.put(Key::request(c, request)?, record.encode())?;
        let mut id = [0; 32];
        id[..16].copy_from_slice(&request);
        plan.credits.push(match body {
            HistoryBody::Text(text) => CreditAction::Queue {
                context: c, sequence, id, body: text.into_bytes(),
            },
            HistoryBody::File(body) => CreditAction::QueueFile {
                context: c, sequence, id, body,
            },
            HistoryBody::Revision(body) | HistoryBody::ReplyRevision(body) => CreditAction::QueueRevision { context: c, sequence, id, body },
            HistoryBody::Reaction(body) => CreditAction::QueueReaction { context: c, sequence, id, body },
            HistoryBody::Reply(body) => CreditAction::QueueReply { context: c, sequence, id, body },
        });
        self.history_execute(plan)?;
        self.enqueued = Some((c, request, sequence));
        Ok(())
    }
    fn history_rows(
        &mut self,
        c: u8,
        identity: &Identity,
        mut heads: Heads,
        rows: Vec<PreparedReadable>,
        native: HistoryNativeTransition,
        genesis: bool,
    ) -> Result<Plan> {
        let mut p = Plan::new(
            c,
            if genesis {
                Purpose::Genesis
            } else {
                Purpose::Text
            },
        );
        let mut staged = BTreeMap::<Id, Binding>::new();
        p.reading_view = Some(heads.view);
        let mut frame_ids = Vec::new();
        let mut queue_start = 0;
        let epoch = self.scoped_active_boundary(c)?;
        for row in rows {
            if let Some(span) = epoch.as_ref() {
                let expected = span.authorization.claim().next_epochs[usize::from(span.slot)];
                if row.format != 2 || row.scope.context != identity.init.scope.context
                    || row.scope.epoch != expected || span.session.as_deref() != Some(&row.scope.session_id) {
                    return Err(Error::Conflict);
                }
            } else if row.scope != identity.init.scope {
                return Err(Error::Conflict);
            }
            if row.kind == 4 && !self.root.layout.supports_attachments() {
                return Err(Error::UnsupportedRuntimeProfile);
            }
            if matches!(row.kind, kilogram_protocol::replies_v1::DIRECT_KIND | kilogram_protocol::replies_v1::DIRECT_REVISION_KIND)
                && !self.root.layout.replies()
            {
                return Err(Error::UnsupportedRuntimeProfile);
            }
            let id = row.event_id()?;
            let binding = Binding {
                format: row.format,
                view: heads.view,
                kind: row.kind,
                role: row.role,
                ordinal: row.ordinal,
                sequence: row.sequence,
                request: row.request,
                previous: row.previous,
                core_offset: row.core_offset,
                core_len: row.core_len,
                core_hash: hash_parts(
                    b"kg:history2:core\0",
                    &[
                        &[row.format],
                        core_span(&row.source, row.core_offset, row.core_len)?,
                    ],
                ),
                source_hash: hash_parts(b"kg:history2:source\0", &[&[row.format], &row.source]),
                parents: row.parents,
            };
            binding.check()?;
            let role = usize::from(binding.role);
            if genesis {
                let ordered = match &epoch {
                    Some(span) => binding.ordinal == span.base[role]
                        && heads.frontiers[role] == span.base[role]
                        && binding.previous == heads.tails[role]
                        && heads.tails[role] == Some(span.previous[role])
                        && if role == 0 {
                            heads.frontiers[1] == span.base[1]
                        } else {
                            span.base[0].checked_add(1) == Some(heads.frontiers[0])
                        },
                    None => heads.tails[role].is_none()
                        && if role == 0 { heads.tails[1].is_none() } else { heads.tails[0].is_some() },
                };
                if is_user_event(binding.kind) || !row.text.is_empty() || !ordered {
                    return Err(Error::Conflict);
                }
            } else if !is_user_event(binding.kind)
                || heads.tails.contains(&None)
                || binding.ordinal != heads.frontiers[role]
                || binding.previous != heads.tails[role]
            {
                return Err(Error::Conflict);
            }
            for parent in &binding.parents {
                let parent_binding = if let Some(b) = staged.get(&parent.event) {
                    b.clone()
                } else {
                    let (b, _) = self
                        .projection_for(c, parent.event, &heads.view, true)?
                        .ok_or(Error::Integrity("history writer parent"))?;
                    if id_value(&self.hrequired(lane(c, parent.role, parent.ordinal)?)?)?
                        != parent.event
                    {
                        return Err(Error::Conflict);
                    }
                    b
                };
                if parent.event == id
                    || !is_user_event(parent_binding.kind)
                    || parent_binding.role != parent.role
                    || parent_binding.ordinal != parent.ordinal
                    || parent.ordinal >= heads.frontiers[usize::from(parent.role)]
                {
                    return Err(Error::Conflict);
                }
            }
            let event_key = Key::hash(c, Namespace::Event, id)?;
            let projection_key = Key::hash(c, Namespace::Projection, id)?;
            let lane_key = lane(c, binding.role, binding.ordinal)?;
            let mut records = vec![
                event_key,
                projection_key,
                lane_key,
                heads_key(c)?,
                Key::hash(c, Namespace::Native, [0; 32])?,
            ];
            let origin = if genesis {
                Origin::Genesis
            } else if binding.role == identity.init.own_role {
                let (mut request, body) = self
                    .history_request_with_text(c, binding.request, &heads.view,
                        (row.kind == 3).then_some(row.text.as_str()))?
                    .ok_or(Error::Conflict)?;
                let corresponding = match &body {
                    HistoryBody::Text(text) => row.revision.is_none() && row.attachment.is_none() && *text == row.text,
                    HistoryBody::File(file) => row.revision.is_none() && row.text.is_empty() && row.attachment.as_ref() == Some(file),
                    HistoryBody::Revision(revision) | HistoryBody::ReplyRevision(revision) => row.revision.as_ref() == Some(revision),
                    HistoryBody::Reply(reply) => row.reply.as_ref() == Some(reply),
                    HistoryBody::Reaction(reaction) => row.reaction.as_ref() == Some(reaction),
                };
                if request.event.is_some() || body.kind() != binding.kind || !corresponding {
                    return Err(Error::Conflict);
                }
                let first = Key::ordinal(c, Namespace::Queue, queue_start)?;
                let slot = first.slot()?;
                let minimum = self
                    .tree
                    .range(slot as u16, self.root.roots[slot], first.bytes, 1)?;
                if minimum.first().map(|n| n.prefix)
                    != Some(Key::ordinal(c, Namespace::Queue, request.queue)?.bytes)
                {
                    return Err(Error::Conflict);
                }
                queue_start = request
                    .queue
                    .checked_add(1)
                    .ok_or(Error::Bound("history FIFO overflow"))?;
                request.event = Some(id);
                let request_key = Key::request(c, binding.request)?;
                records.push(request_key);
                p.put(request_key, request.encode())?;
                let mut handle = [0; 32];
                handle[..16].copy_from_slice(&binding.request);
                Origin::Local {
                    queue: request.queue,
                    handle,
                }
            } else {
                let pending = credits::pending_view(&self.hrequired(Key::ordinal(
                    c,
                    Namespace::Pending,
                    binding.ordinal,
                )?)?)?;
                if pending.event != id || pending.body != row.source {
                    return Err(Error::Conflict);
                }
                let receipt_key = receipt(c, binding.role, binding.ordinal)?;
                records.push(receipt_key);
                p.put(receipt_key, id.to_vec())?;
                Origin::Peer
            };
            let scoped = self.scoped_author(c, &row.source)?;
            if self.root.layout.reading() && matches!(origin, Origin::Peer) && row.revision.is_none() && row.reaction.is_none() {
                p.reading_points.push(reading::DirectPoint { event: id, role: binding.role, before: heads.frontiers });
            }
            p.put(event_key, row.source)?;
            let binding_bytes = binding.encode()?;
            let projection = if let Some(reaction) = &row.reaction {
                ProjectionValue::encode_reaction(&binding_bytes, reaction)?
            } else if let Some(reply) = &row.reply {
                ProjectionValue::encode_reply(&binding_bytes, reply)?
            } else if let Some(revision) = &row.revision {
                if row.kind == kilogram_protocol::replies_v1::DIRECT_REVISION_KIND {
                    ProjectionValue::encode_reply_revision(&binding_bytes, revision)?
                } else {
                    ProjectionValue::encode_revision(&binding_bytes, revision)?
                }
            } else {
                ProjectionValue {
                    text: row.text,
                    binding: binding_bytes,
                    attachment: row.attachment,
                }.encode()?
            };
            p.put(projection_key, projection)?;
            p.put(lane_key, id.to_vec())?;
            for auth in &row.extras.auth {
                records.push(add_auth(&mut p, auth)?);
            }
            if let Some(seen) = row.extras.seen {
                let key = Key::hash(
                    c,
                    if role == 0 {
                        Namespace::SeenA
                    } else {
                        Namespace::SeenB
                    },
                    seen.key,
                )?;
                let mut value = seen.generation.to_be_bytes().to_vec();
                value.extend(id);
                p.put(key, value)?;
                records.push(key);
            }
            if let Some((key, evidence)) = scoped {
                let value = postcard::to_allocvec(&evidence).map_err(|_| Error::Bound("scoped author evidence"))?;
                p.put(key, value)?;
                records.push(key);
            } else if let Some(slot) = row.extras.author_slot {
                let ns = match slot {
                    0 => Namespace::Author0,
                    1 => Namespace::Author1,
                    2 => Namespace::Author2,
                    3 if self.root.layout.is_contacts() => Namespace::Author3,
                    4 if self.root.layout.is_contacts() => Namespace::Author4,
                    _ => return Err(Error::Bound("history Author slot")),
                };
                let key = Key::ordinal(c, ns, binding.sequence)?;
                let mut value = identity.init.scope.context.to_vec();
                value.extend(id);
                p.put(key, value)?;
                records.push(key);
            }
            records.sort();
            records.dedup();
            match origin {
                Origin::Genesis => (),
                Origin::Local { queue, handle } => p.credits.push(CreditAction::Materialize {
                    context: c,
                    queue,
                    request: handle,
                    ordinal: binding.ordinal,
                    event: id,
                    records: records.clone(),
                }),
                Origin::Peer => p.credits.push(CreditAction::Readable {
                    context: c,
                    ordinal: binding.ordinal,
                    event: id,
                    records: records.clone(),
                }),
            }
            p.rows.push(RowClaim {
                event: id,
                role: binding.role,
                ordinal: binding.ordinal,
                origin,
                refs: records,
            });
            heads.tails[role] = Some(id);
            if !genesis || epoch.is_some() {
                heads.frontiers[role] = heads.frontiers[role]
                    .checked_add(1)
                    .ok_or(Error::Bound("history frontier overflow"))?;
            }
            staged.insert(id, binding);
            frame_ids.push(id);
        }
        if frame_ids != native.frame_ids {
            return Err(Error::Conflict);
        }
        let key = Key::hash(c, Namespace::Native, [0; 32])?;
        // The transition compares an ordinary blob digest, not the
        // domain-bound value hash in the authenticated leaf. A shape hit
        // has proved the current leaf and the exact encrypted bytes.
        let old = match self.history_structure(key)? {
            None => None,
            Some(VerifiedRead::Bytes(raw)) => Some(*blake3::hash(&raw).as_bytes()),
            Some(VerifiedRead::Structure(checked_envelopes::Shape::Native(_, hash))) => Some(hash),
            Some(VerifiedRead::Structure(_)) => return Err(Error::Integrity("Native shape")),
        };
        if old != native.before_hash {
            return Err(Error::Conflict);
        }
        if old.is_none() && (!genesis || p.rows.first().is_none_or(|r| r.role != 0)) {
            return Err(Error::Conflict);
        }
        p.put(key, native.after_blob)?;
        p.put(heads_key(c)?, heads.encode())?;
        Ok(p)
    }
    fn history_validate_plan(&mut self, p: &Plan) -> Result<()> {
        self.history2_extra_check(p)?;
        let c = p.context;
        if !p.puts.keys().eq(p.allowed.iter()) {
            return Err(Error::Bound("history extra effect"));
        }
        let expected_actions = match p.purpose {
            Purpose::Init | Purpose::Genesis => p.credits.is_empty(),
            Purpose::Text => {
                !p.rows.is_empty() && p.rows.len() <= 4 && p.credits.len() == p.rows.len()
            }
            Purpose::Pending => p.credits.len() == 1 || p.credits.len() == 2,
            _ => p.credits.len() == 1,
        };
        if !expected_actions {
            return Err(Error::Bound("history transition cardinality"));
        }
        if p.purpose == Purpose::Pending {
            let Some(CreditAction::Pending { ordinal, event, .. }) = p.credits.first() else {
                return Err(Error::Conflict);
            };
            if p.credits.get(1).is_some_and(|a|!matches!(a,CreditAction::CapturePending {ordinal:n,event:id,..} if n==ordinal && id==event)) {
                return Err(Error::Conflict);
            }
        }
        // The entire validation runs on one unchanged Work. All row and
        // control checks refer to this pre-write view, never to staged heads.
        let prior = if p.rows.is_empty() {
            None
        } else {
            let (identity, heads) = self.history_view(c)?;
            Some((identity.init.own_role, heads.view))
        };
        for (key, value) in &p.puts {
            if key.context != c {
                return Err(Error::Bound("history cross-context effect"));
            }
            if key.namespace == Namespace::ScopedAuthor {
                self.check_scoped_author_write(*key, value)?;
            }
            let slot = key.slot()?;
            if key.namespace.global() {
                if !self.valid_global_scope(key.namespace, c, value)? {
                    return Err(Error::Conflict);
                }
                if let Some(leaf) = self
                    .tree
                    .find(slot as u16, self.root.roots[slot], key.bytes)?
                    && !matches!(leaf.body,tree::Body::Leaf {owner,..} if owner == key.quota_owner())
                {
                    return Err(Error::Conflict);
                }
            }
            let allowed = match p.purpose {
                Purpose::Init => {
                    *key == identity_key(c)?
                        || *key == heads_key(c)?
                        || key.namespace == Namespace::Control
                            && self.history2_allowed_control(p, *key, value, prior.map(|(_, view)| view))?
                }
                Purpose::Queue => key.namespace == Namespace::Request,
                Purpose::Pending | Purpose::Capture => key.namespace == Namespace::Auth,
                Purpose::Repair => false,
                Purpose::Ack => {
                    key.namespace == Namespace::Control
                        && self.history2_allowed_control(p, *key, value, prior.map(|(_, view)| view))?
                        || matches!(
                            key.namespace,
                            Namespace::ReceiptA | Namespace::ReceiptB | Namespace::Auth
                        )
                }
                Purpose::Genesis | Purpose::Text => match key.namespace {
                    Namespace::Control => self.history2_allowed_control(p, *key, value, prior.map(|(_, view)| view))?,
                    Namespace::Event | Namespace::Projection => {
                        p.rows.iter().any(|r| r.event == key.bytes)
                    }
                    Namespace::LaneA | Namespace::LaneB => p
                        .rows
                        .iter()
                        .any(|r| lane(c, r.role, r.ordinal).is_ok_and(|k| k == *key)),
                    Namespace::Current => *key == heads_key(c)?,
                    Namespace::Native => key.bytes == [0; 32],
                    Namespace::Auth
                    | Namespace::SeenA
                    | Namespace::SeenB
                    | Namespace::Author0
                    | Namespace::Author1
                    | Namespace::Author2
                    | Namespace::Author3
                    | Namespace::Author4
                    | Namespace::ScopedAuthor
                    | Namespace::Request
                    | Namespace::ReceiptA
                    | Namespace::ReceiptB => p.rows.iter().any(|r| r.refs.contains(key)),
                    _ => false,
                },
            };
            if !allowed {
                return Err(Error::Bound("history effect purpose/correspondence"));
            }
        }
        let mut slots = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut consumed = BTreeSet::new();
        let mut matched = BTreeSet::new();
        for row in &p.rows {
            if !slots.insert((row.role, row.ordinal)) || !ids.insert(row.event) {
                return Err(Error::Conflict);
            }
            for key in [
                Key::hash(c, Namespace::Event, row.event)?,
                Key::hash(c, Namespace::Projection, row.event)?,
                lane(c, row.role, row.ordinal)?,
            ] {
                if !p.puts.contains_key(&key) || self.hget(key)?.is_some() {
                    return Err(Error::Conflict);
                }
            }
            let (projection, revision, reply, reaction) = ProjectionValue::decode_fields(
                p.puts
                    .get(&Key::hash(c, Namespace::Projection, row.event)?)
                    .ok_or(Error::Conflict)?,
            )?;
            let binding = Binding::decode(&projection.binding)?;
            let (own_role, view) = prior.ok_or(Error::Integrity("missing pre-write view"))?;
            if binding.view != view
                || binding.role != row.role
                || binding.ordinal != row.ordinal
            {
                return Err(Error::Conflict);
            }
            let source = p
                .puts
                .get(&Key::hash(c, Namespace::Event, row.event)?)
                .ok_or(Error::Conflict)?;
            binding.verify_source(row.event, source)?;
            match row.origin {
                Origin::Genesis => {
                    if is_user_event(binding.kind) || !projection.text.is_empty() || projection.attachment.is_some() {
                        return Err(Error::Conflict);
                    }
                }
                Origin::Local { queue, handle } => {
                    let (ticket, body) = credits::history_ticket(
                        &self.hrequired(Key::ordinal(c, Namespace::Queue, queue)?)?,
                        1,
                    )?;
                    let mut expected_handle = [0; 32];
                    expected_handle[..16].copy_from_slice(&binding.request);
                    let request = RequestRecord::decode(
                        p.puts
                            .get(&Key::request(c, binding.request)?)
                            .ok_or(Error::Conflict)?,
                    )?;
                    let projected = match (projection.attachment, revision, reply, reaction) {
                         (_, _, _, Some(reaction)) => HistoryBody::Reaction(reaction),
                        (_, Some(revision), _, _) if binding.kind == kilogram_protocol::replies_v1::DIRECT_REVISION_KIND => HistoryBody::ReplyRevision(revision),
                        (_, Some(revision), _, _) => HistoryBody::Revision(revision),
                        (_, _, Some(reply), _) => HistoryBody::Reply(reply),
                        (Some(file), _, _, _) => HistoryBody::File(file),
                        _ => HistoryBody::Text(projection.text),
                    };
                    if !is_user_event(binding.kind)
                        || row.role != own_role
                        || ticket != handle
                        || handle != expected_handle
                        || body != projected.as_bytes()
                        || request.queue != queue
                        || request.request != binding.request
                        || request.event != Some(row.event)
                        || request.kind != binding.kind
                        || request.kind != projected.kind()
                        || request.body_hash != projected.digest(self.root.context_id(c)?)?
                    {
                        return Err(Error::Conflict);
                    }
                }
                Origin::Peer => {
                    let pending = credits::pending_view(&self.hrequired(Key::ordinal(
                        c,
                        Namespace::Pending,
                        row.ordinal,
                    )?)?)?;
                    let receipt = receipt(c, row.role, row.ordinal)?;
                    if !is_user_event(binding.kind)
                        || row.role == own_role
                        || pending.event != row.event
                        || pending.body != *source
                        || p.puts.get(&receipt).is_none_or(|v| *v != row.event)
                    {
                        return Err(Error::Conflict);
                    }
                }
            }
        }
        for action in &p.credits {
            if credit_context(action) != c
                || refs(action)
                    .iter()
                    .any(|key| key.context != c || !p.allowed.contains(key))
            {
                return Err(Error::Bound("history cross-context/extra credit ref"));
            }
            let consumption = match action {
                CreditAction::Materialize {
                    queue,
                    request,
                    ordinal,
                    event,
                    records,
                    ..
                } => {
                    let row = p.rows.iter().find(|r| r.event == *event && r.ordinal == *ordinal
                        && matches!(r.origin,Origin::Local {queue:q,handle:h} if q == *queue && h == *request)
                        && r.refs == *records).ok_or(Error::Conflict)?;
                    Some((0, *queue, row.event))
                }
                CreditAction::Readable {
                    ordinal,
                    event,
                    records,
                    ..
                } => {
                    let row = p
                        .rows
                        .iter()
                        .find(|r| {
                            r.event == *event
                                && r.ordinal == *ordinal
                                && matches!(r.origin, Origin::Peer)
                                && r.refs == *records
                        })
                        .ok_or(Error::Conflict)?;
                    Some((1, *ordinal, row.event))
                }
                _ => None,
            };
            if let Some((kind, key, event)) = consumption
                && (p.purpose != Purpose::Text
                    || !consumed.insert((kind, key))
                    || !matched.insert(event))
            {
                return Err(Error::Conflict);
            }
            let allowed = match p.purpose {
                Purpose::Init | Purpose::Genesis => false,
                Purpose::Text => matches!(
                    action,
                    CreditAction::Materialize { .. } | CreditAction::Readable { .. }
                ),
                Purpose::Queue => matches!(action, CreditAction::Queue { .. } | CreditAction::QueueFile { .. } | CreditAction::QueueRevision { .. } | CreditAction::QueueReply { .. } | CreditAction::QueueReaction { .. }),
                Purpose::Pending => matches!(
                    action,
                    CreditAction::Pending { .. } | CreditAction::CapturePending { .. }
                ),
                Purpose::Capture => matches!(action, CreditAction::CapturePending { .. }),
                Purpose::Repair => matches!(
                    action,
                    CreditAction::Grant { .. }
                        | CreditAction::CancelGrant { .. }
                        | CreditAction::Refill { .. }
                ),
                Purpose::Ack => matches!(action, CreditAction::Acknowledge { .. }),
            };
            if !allowed {
                return Err(Error::Bound("history credit purpose"));
            }
        }
        let expected: BTreeSet<_> = p
            .rows
            .iter()
            .filter(|r| !matches!(r.origin, Origin::Genesis))
            .map(|r| r.event)
            .collect();
        if matched != expected {
            return Err(Error::Conflict);
        }
        let native_key = Key::hash(c, Namespace::Native, [0; 32])?;
        let has_source = matches!(p.purpose, Purpose::Text | Purpose::Genesis);
        let genesis_position = if p.purpose == Purpose::Genesis && p.rows.len() == 1 {
            Some(self.runtime_position(c, p.rows[0].role, 0)?)
        } else {
            None
        };
        if p.puts.contains_key(&native_key) != has_source
            || has_source && p.rows.is_empty()
            || p.purpose == Purpose::Text && p.rows.iter().any(|r| r.ordinal == 0)
            || p.purpose == Purpose::Genesis && genesis_position != p.rows.first().map(|row| row.ordinal)
            || !has_source && !p.rows.is_empty()
        {
            return Err(Error::Bound("history Native/source purpose"));
        }
        Ok(())
    }
    pub(in crate::vault::indexed_dialog) fn check_scoped_author_write(&mut self, key: Key, value: &[u8]) -> Result<()> {
        if self.hget(key)?.is_some_and(|saved| saved != value) {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    fn history_execute(&mut self, mut p: Plan) -> Result<()> {
        profiled!(WriterValidation, self.history_validate_plan(&p))?;
        #[cfg(feature = "verification-scoped-fixture")]
        if p.purpose == Purpose::Text {
            crate::vault::indexed_dialog::direct_probe::mark("rows_validated");
        }
        if p.purpose == Purpose::Text && p.protocol2 && scoped_context_index(p.context).is_some() {
            for row in &p.rows {
                self.append_history_segment(p.context, row.role, row.ordinal, row.event, &mut p.puts)?;
            }
        }
        for (key, value) in p.puts {
            self.put(key, &value, 0, false)?;
        }
        #[cfg(feature = "verification-scoped-fixture")]
        if p.purpose == Purpose::Text {
            crate::vault::indexed_dialog::direct_probe::mark("rows_written");
        }
        for action in p.credits {
            credits::apply(self, action)?;
        }
        if let Some(view) = p.reading_view {
            if p.purpose == Purpose::Init {
                self.reading_bind_direct(p.context, view, false)?;
            } else {
                self.reading_arrivals_direct(p.context, view, p.reading_points)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests as f;
    use super::*;

    #[test]
    fn history_private_lowering_rejects_empty_extra_double_cross_context_and_old_event_consumes()
    -> f::TestResult {
        let (_dir, mut store) = f::fixture()?;
        let genesis = f::setup(&mut store, 0)?;
        let old = f::prepared(0, 0, 1, Some(genesis[0]), [1; 16], "hello", vec![])?;
        f::append(&mut store, 0, old.clone())?;
        f::apply(
            &mut store,
            0,
            HistoryOperation::QueueAccept {
                request: [2; 16],
                text: "hello".into(),
            },
        )?;
        let row = f::prepared(0, 0, 2, Some(old.event_id()?), [2; 16], "hello", vec![])?;
        let native = f::native(&mut store, 0, std::slice::from_ref(&row))?;
        let tx = store.vault.database.begin_read()?;
        let nodes = tx.open_table(NODES)?;
        let values = tx.open_table(VALUES)?;
        let mut w = Work::new(&nodes, &values, &store.crypto, store.root.clone());
        let (identity, heads) = w.history_view(0)?;
        let valid = w.history_rows(0, &identity, heads, vec![row], native, false)?;
        w.history_validate_plan(&valid)?;
        let before = w.root.encode().to_vec();
        for case in 0..9 {
            let mut p = valid.clone();
            match case {
                0 => p.rows.clear(),
                1 => p.credits.push(p.credits[0].clone()),
                2 => {
                    if let CreditAction::Materialize { request, .. } = &mut p.credits[0] {
                        request[0] ^= 1;
                    }
                }
                3 => {
                    if let CreditAction::Materialize { context, .. } = &mut p.credits[0] {
                        *context = 1;
                    }
                }
                4 => {
                    if let CreditAction::Materialize { ordinal, .. } = &mut p.credits[0] {
                        *ordinal += 1;
                    }
                }
                5 => {
                    if let CreditAction::Materialize { records, .. } = &mut p.credits[0] {
                        records.push(Key::hash(1, Namespace::Auth, f::id(9))?);
                    }
                }
                6 => {
                    p.puts
                        .insert(Key::hash(1, Namespace::Current, f::id(9))?, vec![1]);
                }
                7 => p.rows.push(p.rows[0].clone()),
                _ => {
                    p.credits.clear();
                }
            }
            assert!(w.history_validate_plan(&p).is_err(), "case{case}");
            assert_eq!(w.root.encode().to_vec(), before);
            assert!(w.changed.is_empty() && w.tree.changed.is_empty());
        }
        // Exact review1 trace, structurally unrepresentable through HistoryOperation.
        let mut trace = Plan::new(0, Purpose::Text);
        let q = match valid.rows[0].origin {
            Origin::Local { queue, .. } => queue,
            _ => return Err("local fixture".into()),
        };
        let mut request = [0; 32];
        request[..16].copy_from_slice(&[2; 16]);
        trace.credits.push(CreditAction::Materialize {
            context: 0,
            queue: q,
            request,
            ordinal: 2,
            event: old.event_id()?,
            records: vec![
                Key::hash(0, Namespace::Event, old.event_id()?)?,
                Key::hash(0, Namespace::Projection, old.event_id()?)?,
            ],
        });
        assert!(w.history_validate_plan(&trace).is_err());
        assert_eq!(w.root.encode().to_vec(), before);
        // An existing identical source cannot become a new row in another purpose.
        let mut old_plan = valid.clone();
        old_plan.rows[0].event = old.event_id()?;
        assert!(w.history_validate_plan(&old_plan).is_err());
        Ok(())
    }

    #[test]
    fn history_private_partial_foreign_malformed_heads_and_tails_never_initialize() -> f::TestResult
    {
        let (_dir, mut store) = f::fixture()?;
        let genesis = f::setup(&mut store, 0)?;
        f::append(
            &mut store,
            0,
            f::prepared(0, 0, 1, Some(genesis[0]), [1; 16], "body", vec![])?,
        )?;
        let tx = store.vault.database.begin_read()?;
        let nodes = tx.open_table(NODES)?;
        let values = tx.open_table(VALUES)?;
        for case in 0..8 {
            let mut w = Work::new(&nodes, &values, &store.crypto, store.root.clone());
            let (mut identity, mut heads) = w.history_view(0)?;
            match case {
                0 => w.remove(identity_key(0)?)?,
                1 => w.remove(heads_key(0)?)?,
                2 => {
                    heads.view[0] ^= 1;
                    w.put(heads_key(0)?, &heads.encode(), 0, false)?;
                }
                3 => w.put(heads_key(0)?, b"bad codec", 0, false)?,
                4 => {
                    heads.tails[0] = Some(f::id(999));
                    w.put(heads_key(0)?, &heads.encode(), 0, false)?;
                }
                5 => {
                    identity.incarnation[0] ^= 1;
                    w.put(identity_key(0)?, &identity.encode()?, 0, true)?;
                }
                6 => {
                    w.root.roots[lane(0, 0, 0)?.slot()?].count += 1;
                }
                _ => {
                    heads.tails[0] = None;
                    heads.frontiers[0] = 1;
                    w.root.roots[lane(0, 0, 0)?.slot()?] = Summary::default();
                    w.put(heads_key(0)?, &heads.encode(), 0, false)?;
                }
            }
            let before = w.root.encode().to_vec();
            let changes = w.changed.clone();
            let changed_nodes = w.tree.changed.clone();
            assert!(
                w.history_apply(0, HistoryOperation::Init(f::init(0)))
                    .is_err(),
                "case{case}"
            );
            assert_eq!(w.root.encode().to_vec(), before);
            assert_eq!(w.changed, changes);
            assert_eq!(w.tree.changed, changed_nodes);
        }
        Ok(())
    }
}
