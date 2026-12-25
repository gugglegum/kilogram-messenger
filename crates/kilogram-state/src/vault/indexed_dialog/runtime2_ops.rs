use super::*;
use crate::vault::indexed_dialog::history::protocol2::source::{
    read_event2, read_fresh_binding2, read_runtime_locator, read_runtime_offer, read_runtime_ready,
    runtime_credential_parts,
};
use kilogram_protocol::ordered_dialog_v2::is_user_event;

#[derive(Clone, Copy)]
enum LocatorPurpose {
    Own,
    ManualPeer,
    AutoLanPeerHint,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuntimePeerPin {
    pub account: Id,
    pub certificate: Id,
    pub revision: u64,
    pub authority: Vec<u8>,
}
#[derive(Clone, Serialize)]
pub struct RuntimeFence {
    pub context_generation: u64,
    pub policy_generation: u64,
    pub native_hash: Option<Id>,
    pub own_sequence: u64,
    pub wall: u64,
    /// Omitted for legacy serialization; mandatory for contacts snapshots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_policy_generation: Option<u64>,
}
impl RuntimeHead {
    /// A committed, contiguous peer row is already evidence for this prefix.
    /// A later advertised tip still governs repair until we catch up to it.
    fn observe_peer_source(&mut self, next: u64, last: Option<Id>) -> Result<bool> {
        if (next == 0) != last.is_none()
            || (next == self.peer_source_next && last != self.peer_source_last)
        {
            return Err(Error::Conflict);
        }
        if next <= self.peer_source_next {
            return Ok(false);
        }
        self.peer_source_next = next;
        self.peer_source_last = last;
        Ok(true)
    }
}

impl RuntimeSnapshot {
    pub fn fence(&self, wall: u64) -> RuntimeFence {
        RuntimeFence {
            context_generation: self.head.generation,
            policy_generation: self.profile.policy_generation,
            native_hash: self.head.native_hash,
            own_sequence: self.profile.next_author_sequence,
            wall,
            account_policy_generation: self.account_policy_generation,
        }
    }
}
#[derive(Clone, Serialize)]
pub struct RuntimeGenesisStep {
    pub row: HistoryReadable2,
    pub native: HistoryNativeTransition,
}
impl RuntimeOperation {
    pub fn captured_wall(&self) -> Option<u64> {
        self.context_fence().map(|(_, f)| f.wall)
    }
    pub(in crate::vault::indexed_dialog) fn bound(&self) -> Result<()> {
        fn selection(s: &RuntimeSelection) -> Result<()> {
            if s.initial_pair.len() > 192 * 1024
                || s.selected_consent.len() > 4096
                || s.offer.len() > 1024
                || s.grant.len() > 1024
                || s.proof.len() > 16 * 1024
            {
                return Err(Error::Bound("runtime selection"));
            }
            Ok(())
        }
        fn row(r: &HistoryReadable2) -> Result<()> {
            if r.source.len() > 16 * 1024
                || r.text.len() > 4096
                || r.auth.len() > 2
                || r.receiver_receipt.as_ref().is_some_and(|v| v.len() > 1024)
            {
                return Err(Error::Bound("runtime native row"));
            }
            for auth in &r.auth {
                auth.check_bound()?;
            }
            Ok(())
        }
        match self {
            Self::InstallContext { spec, .. } => {
                packed(spec, SPEC_BYTES)?;
            }
            Self::PinAuthority { raw, .. } if raw.is_empty() || raw.len() > 16 * 1024 => {
                return Err(Error::Bound("authority"));
            }
            Self::RenewConsent { raw, .. } | Self::HistoricalConsent { raw, .. }
                if raw.is_empty() || raw.len() > 4096 =>
            {
                return Err(Error::Bound("consent"));
            }
            Self::Locator { raw, .. } if raw.len() > 8192 => return Err(Error::Bound("locator")),
            Self::AutoLanPeerHint { raw, .. } if raw.is_empty() || raw.len() > 244 => {
                return Err(Error::Bound("Auto LAN peer hint"));
            }
            Self::PrepareOffer {
                selection: s,
                private,
                ..
            }
            | Self::ReserveGrant {
                selection: s,
                private,
                ..
            } => {
                selection(s)?;
                if private.is_empty() || private.len() > 128 * 1024 {
                    return Err(Error::Bound("pre-session native"));
                }
            }
            Self::Genesis {
                selection: s,
                steps,
                ..
            } => {
                selection(s)?;
                if steps.is_empty() || steps.len() > 2 {
                    return Err(Error::Bound("runtime genesis steps"));
                }
                for step in steps {
                    row(&step.row)?;
                    step.native.check_bound()?;
                }
            }
            Self::Ready { raw, .. } if raw.len() > 1024 => return Err(Error::Bound("Ready")),
            Self::Queue { text, .. } if text.len() > 4096 => return Err(Error::Bound("Text")),
            Self::SendText { rows, native, context, .. }
            | Self::ReceiveText {
                rows,
                native,
                context,
                ..
            } => {
                let [r] = rows.as_slice() else {
                    return Err(Error::Bound("single live text"));
                };
                row(r)?;
                native.check_bound()?;
                let e = read_event2(&r.source)?;
                if scoped_context_index(*context).is_none()
                    || e.kind != 3
                    || e.n == 0
                    || e.author != r.readable_author_ref
                    || r.receiver_receipt.is_some() != matches!(self, Self::ReceiveText { .. })
                    || r.attachment.is_some()
                    || r.revision.is_some()
                    || r.reply.is_some()
                    || r.reaction.is_some()
                {
                    return Err(Error::Conflict);
                }
            }
            Self::Materialize { rows, native, .. } | Self::Drain { rows, native, .. } => {
                if rows.is_empty() || rows.len() > 4 {
                    return Err(Error::Bound("runtime native batch"));
                }
                for r in rows {
                    row(r)?;
                }
                native.check_bound()?;
            }
            Self::AcceptPending { source, auth, .. } => {
                if source.len() > 16 * 1024 || auth.len() > 2 {
                    return Err(Error::Bound("pending input"));
                }
                for a in auth {
                    a.check_bound()?;
                }
            }
            Self::Acknowledge { raw, auth, .. } => {
                if raw.len() > 1024 || auth.len() > 1 {
                    return Err(Error::Bound("ACK input"));
                }
                for a in auth {
                    a.check_bound()?;
                }
            }
            Self::AckProgress { ids, .. } if ids.is_empty() || ids.len() > 32 => {
                return Err(Error::Bound("ACK cursor batch"));
            }
            Self::Block {
                reason, evidence, ..
            } if reason.len() > 1024
                || evidence.is_empty()
                || evidence.len() > 4
                || evidence.iter().any(|v| v.is_empty() || v.len() > 16 * 1024) =>
            {
                return Err(Error::Bound("block evidence"));
            }
            _ => {}
        }
        Ok(())
    }
    pub(in crate::vault::indexed_dialog) fn context_fence(&self) -> Option<(u8, &RuntimeFence)> {
        match self {
            Self::InstallContext { .. } | Self::PinAuthority { .. } => None,
            Self::RenewConsent { context, fence, .. }
            | Self::Locator { context, fence, .. }
            | Self::AutoLanPeerHint { context, fence, .. }
            | Self::PrepareOffer { context, fence, .. }
            | Self::ReserveGrant { context, fence, .. }
            | Self::HistoricalConsent { context, fence, .. }
            | Self::Genesis { context, fence, .. }
            | Self::Ready { context, fence, .. }
            | Self::Queue { context, fence, .. }
            | Self::QueueFile { context, fence, .. }
            | Self::QueueRevision { context, fence, .. }
            | Self::RetireRevision { context, fence, .. }
            | Self::QueueReply { context, fence, .. }
            | Self::QueueReplyRevision { context, fence, .. }
            | Self::QueueReaction { context, fence, .. } | Self::RetireReaction { context, fence, .. }
            | Self::RetireReply { context, fence, .. }
            | Self::Materialize { context, fence, .. }
            | Self::AcceptPending { context, fence, .. }
            | Self::Drain { context, fence, .. }
            | Self::ReceiveText { context, fence, .. }
            | Self::SendText { context, fence, .. }
            | Self::Acknowledge { context, fence, .. }
            | Self::Repair { context, fence, .. }
            | Self::AckProgress { context, fence, .. }
            | Self::PeerHead { context, fence, .. }
            | Self::Block { context, fence, .. } => Some((*context, fence)),
        }
    }
}
impl<
    'a,
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
> Work<'a, N, V>
{
    pub(super) fn runtime_record(&mut self, c: u8, name: &[u8]) -> Result<Option<Vec<u8>>> {
        let key = key(c, name)?;
        match name {
            b"spec" | b"head" | b"selection" => self.get_metadata(key),
            b"pre-native" => {
                #[cfg(test)]
                profile::get(self.profile_work, key.slot()? as u16, key.bytes);
                profiled!(ValueGet, self.get_verified(key, ReadReuse::EmptyPreNative))
            }
            _ => self.get(key),
        }
    }
    fn rt_read<T: DeserializeOwned>(&mut self, c: u8, name: &[u8], bytes: usize) -> Result<T> {
        let raw = self
            .runtime_record(c, name)?
            .ok_or(Error::Integrity("runtime record absent"))?;
        unpack(&raw, bytes)
    }
    pub(in crate::vault::indexed_dialog) fn rt_head(&mut self, c: u8) -> Result<RuntimeHead> {
        let h: RuntimeHead = self.rt_read(c, b"head", HEAD_BYTES)?;
        h.check()?;
        if h.context != self.root.context_id(c)? || h.role > 1 {
            return Err(Error::Integrity("runtime Head scope"));
        }
        Ok(h)
    }
    fn rt_active(h: &RuntimeHead) -> Result<()> {
        if !h.active || h.phase != 3 || h.ready.iter().any(Option::is_none) || h.blocked.is_some() {
            return Err(Error::PolicyRejected("NeedHandshake/Blocked"));
        }
        Ok(())
    }

    #[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
    pub(in crate::vault::indexed_dialog) fn verification_revision_epoch(&mut self, c: u8, expected: Id, replacement: Id) -> Result<()> {
        let mut head = self.rt_head(c)?;
        Self::rt_active(&head)?;
        if head.epoch != Some(expected) || replacement == expected || replacement == [0; 32] {
            return Err(Error::Conflict);
        }
        head.epoch = Some(replacement);
        self.runtime_put(c, b"head", &head, HEAD_BYTES)
    }

    fn runtime_queue_body(
        &mut self,
        c: u8,
        profile: &RuntimeProfile,
        role: u8,
        request: [u8; 16],
        body: HistoryBody,
    ) -> Result<()> {
        if self.root.layout.reactions()
            && !matches!(&body, HistoryBody::Reaction(_))
            && self.reaction_outcome(request)?.is_some()
        {
            return Err(Error::Conflict);
        }
        let context = self.root.context_id(c)?;
        let digest = body.digest(context)?;
        let incarnation = self.root.scoped_incarnation(c)?;
        // runtime_apply_operation already loaded this exact projection in
        // the current Work. No queue branch stages a new author profile.
        if incarnation.is_some() && self.runtime_scope != Some(c) {
            return Err(Error::OwnerMismatch);
        }
        let device_revision = incarnation.map(|_| profile.enrollment.authority_revision);
        let recovery_epoch = scoped_contacts::ScopedSlot::from_tag(c)
            .and_then(|slot| self.root.contacts.as_ref()?.recovery.as_ref()?.active_scope(slot));
        let binding = history::GlobalRequestBinding {
            context,
            incarnation,
            device_revision,
            recovery_epoch,
            kind: body.kind(),
            digest,
        };
        let global = if self.root.layout.is_contacts() {
            let mut key = Key::request(c, request)?;
            key.namespace = Namespace::GlobalRequest;
            if let Some(raw) = self.get(key)? {
                let old = history::decode_global_request(&raw)?;
                let initial_scoped_compatibility = binding.recovery_epoch.is_none() && old.device_revision.is_none()
                    && old.incarnation.is_some() && self.scoped_active_boundary(c)?.is_none()
                    && history::GlobalRequestBinding { device_revision: None, ..binding } == old;
                if old != binding && !initial_scoped_compatibility {
                    return Err(Error::Conflict);
                }
            }
            // Also covers legacy requests that predate the global index.
            for other in 0..self.root.context_count() as u8 {
                if other != c && self.get(Key::request(other, request)?)?.is_some() {
                    return Err(Error::Conflict);
                }
            }
            Some(key)
        } else {
            None
        };
        if let Some((_, old)) = self.runtime_request(c, request)? {
            return if old == body { Ok(()) } else { Err(Error::Conflict) };
        }
        if binding.incarnation.is_some() {
            let queue_slot = Key::ordinal(c, Namespace::Queue, 0)?.slot()?;
            let needed = self.root.roots[queue_slot].count.checked_add(1)
                .ok_or(Error::Bound("scoped author sequence"))?;
            profile.next_author_sequence.checked_add(needed)
                .ok_or(Error::Bound("scoped author sequence"))?;
        }
        if self.legacy_originals_closed_for_scoped(c, role)? {
            return Err(Error::PolicyRejected("legacy contact originals closed"));
        }
        if let Some(key) = global {
            self.put(key, &binding.encode(), 0, false)?;
        }
        let operation = match body {
            HistoryBody::Text(text) => HistoryOperation::QueueAccept { request, text },
            HistoryBody::File(attachment) => HistoryOperation::QueueAttachment { request, attachment },
            HistoryBody::Revision(revision) => HistoryOperation::QueueRevision { request, revision },
            HistoryBody::Reply(reply) => HistoryOperation::QueueReply { request, reply },
            HistoryBody::Reaction(reaction) => HistoryOperation::QueueReaction { request, reaction },
            HistoryBody::ReplyRevision(revision) => HistoryOperation::QueueReplyRevision { request, revision },
        };
        self.history_apply(c, operation)
    }
    /// Reuse QueueAccept's global binding, FIFO, counter and credit rules.
    /// No intermediate root is published. TextBatch must consume the exact
    /// newly admitted ticket, just as on the two-commit path.
    fn stage_live_queue(
        &mut self,
        c: u8,
        profile: &RuntimeProfile,
        role: u8,
        request: [u8; 16],
        text: &str,
    ) -> Result<()> {
        let queue = Key::ordinal(c, Namespace::Queue, 0)?.slot()?;
        if self.root.roots[queue].count != 0 || !self.scoped_ready(c)? {
            return Err(Error::Conflict);
        }
        self.runtime_queue_body(c, profile, role, request, HistoryBody::Text(text.to_owned()))?;
        if self.enqueued != Some((c, request, self.root.generation))
            || self.root.roots[queue].count != 1
        {
            return Err(Error::Conflict);
        }

        // Charge the two request records at admission, outside FRAME_CREDIT.
        // Check the full intermediate quota including the ticket first. Only
        // subsequent growth of these exact records belongs to materialization.
        self.root.check()?;
        let local = Key::request(c, request)?;
        let global = Key { namespace: Namespace::GlobalRequest, ..local };
        for key in [local, global] {
            let leaf = self.leaf_version(key.slot()? as u16, key.bytes)?
                .ok_or(Error::Integrity("live request leaf"))?;
            self.baseline_charge.insert(key, leaf.charge);
            self.new_charge.insert(key, 0);
        }
        Ok(())
    }

    fn rt_save_head(&mut self, c: u8, mut h: RuntimeHead) -> Result<()> {
        h.generation = h
            .generation
            .checked_add(1)
            .ok_or(Error::Bound("context generation"))?;
        self.runtime_put(c, b"head", &h, HEAD_BYTES)
    }
    fn rt_finish(
        &mut self,
        c: u8,
        h: RuntimeHead,
        p: &mut RuntimeProfile,
        fence: &RuntimeFence,
    ) -> Result<()> {
        p.wall_high_water = p.wall_high_water.max(fence.wall);
        self.rt_save_head(c, h)?;
        if self.root.layout.is_contacts() {
            // Enforce the same serialized bound without parsing our typed
            // profile again. save_projection checks the persisted identity.
            packed(p, PROFILE_BYTES)?;
            self.save_projection(p)
        } else {
            self.runtime_put_key(profile_key()?, p, PROFILE_BYTES)
        }
    }
    pub(in crate::vault::indexed_dialog) fn rt_selection_check(
        &mut self,
        c: u8,
        selection: &RuntimeSelection,
        spec: &RuntimeContextSpec,
    ) -> Result<crate::vault::indexed_dialog::history::protocol2::source::FreshFields> {
        let fields = read_fresh_binding2(&selection.proof)?;
        if fields.c != self.root.context_id(c)?
            || fields.certs != spec.certs
            || fields.offer
                != history_types::hash_parts(b"kg:od2:control-id\0", &[&selection.offer])
            || fields.grant
                != history_types::hash_parts(b"kg:od2:control-id\0", &[&selection.grant])
        {
            return Err(Error::Conflict);
        }
        Ok(fields)
    }
    pub(super) fn runtime_install_peer(
        &mut self,
        p: &mut RuntimeProfile,
        spec: &RuntimeContextSpec,
        revision: u64,
    ) -> Result<()> {
        let role = usize::from(1 - spec.role);
        let (cert, authority) = runtime_credential_parts(&spec.credentials[role])?;
        if cert != spec.certs[role] {
            return Err(Error::Conflict);
        }
        if let Some(pin) = &p.peer {
            if pin.account != spec.accounts[role]
                || pin.certificate != cert
                || (pin.revision == revision && pin.authority.as_slice() != authority.as_ref())
            {
                return Err(Error::Conflict);
            }
            if pin.revision >= revision {
                return Ok(());
            }
        }
        p.peer = Some(RuntimePeerPin {
            account: spec.accounts[role],
            certificate: cert,
            revision,
            authority: authority.into_owned(),
        });
        Ok(())
    }
    pub(super) fn runtime_check_operation(
        &mut self,
        op: &RuntimeOperation,
        retry: bool,
    ) -> Result<Option<CheckedContext>> {
        op.bound()?;
        let (p, account_policy) = match self.runtime_scope {
            Some(c) if scoped_contacts::ScopedSlot::from_tag(c).is_some() => {
                let (profile, policy) = self.scoped_profile_and_policy(c)?;
                (profile, Some(policy))
            }
            Some(c) if self.root.layout.is_contacts() => {
                let account = self.account_profile()?;
                (account.projection(c)?, Some(account.policy_generation))
            }
            _ => (self.runtime_profile()?, None),
        };
        if let Some((c, f)) = op.context_fence() {
            if !retry && self.scoped_authority_changed(c)? {
                return Err(Error::PolicyRejected("scoped authority changed"));
            }
            // Readback and the remaining control exchange can continue. A
            // staged successor has endorsed an exact, fully drained frontier.
            if !retry && matches!(op, RuntimeOperation::Queue { .. }
                | RuntimeOperation::QueueFile { .. } | RuntimeOperation::QueueRevision { .. }
                | RuntimeOperation::QueueReply { .. } | RuntimeOperation::QueueReplyRevision { .. }
                | RuntimeOperation::RetireReply { .. } | RuntimeOperation::QueueReaction { .. } | RuntimeOperation::RetireReaction { .. }
                | RuntimeOperation::RetireRevision { .. } | RuntimeOperation::Materialize { .. }
                | RuntimeOperation::AcceptPending { .. } | RuntimeOperation::Drain { .. }
                | RuntimeOperation::ReceiveText { .. } | RuntimeOperation::SendText { .. }
                | RuntimeOperation::RenewConsent { .. })
                && (self.scoped_advance_pending(c)? || self.root.direct_recovery_frozen(c))
            {
                return Err(Error::PolicyRejected("scoped successor frontier staged"));
            }
            let h = self.rt_head(c)?;
            if !retry
                && (h.generation != f.context_generation
                    || f.account_policy_generation != account_policy
                    || p.policy_generation != f.policy_generation
                    || h.native_hash != f.native_hash
                    || p.next_author_sequence != f.own_sequence)
            {
                return Err(Error::StaleGeneration);
            }
            if !retry && f.wall < p.wall_high_water {
                return Err(Error::PolicyRejected("clock rollback"));
            }
            if !retry {
                return Ok(Some(CheckedContext { context: c, profile: p, head: h }));
            }
        }
        if retry {
            self.rt_retry(op)?;
        }
        Ok(None)
    }
    fn rt_retry(&mut self, op: &RuntimeOperation) -> Result<()> {
        match op {
            RuntimeOperation::PinAuthority {
                account,
                revision,
                raw,
                ..
            } => {
                let p = self.runtime_profile()?;
                let matches = if *account == p.account {
                    p.enrollment.authority_revision == *revision && p.enrollment.authority == *raw
                } else {
                    p.peer.as_ref().is_some_and(|p| {
                        p.account == *account && p.revision == *revision && p.authority == *raw
                    })
                };
                if !matches {
                    return Err(Error::Integrity("authority retry"));
                }
            }
            RuntimeOperation::Genesis {
                context: c, steps, ..
            } => {
                let rows: Vec<_> = steps.iter().map(|s| s.row.clone()).collect();
                self.runtime_retry_native(*c, &rows, &steps.last().ok_or(Error::Conflict)?.native)?;
                self.rt_native_link(*c)?;
            }
            RuntimeOperation::Materialize {
                context: c,
                rows,
                native,
                ..
            }
            | RuntimeOperation::Drain {
                context: c,
                rows,
                native,
                ..
            } => {
                self.runtime_retry_native(*c, rows, native)?;
                self.rt_native_link(*c)?;
            }
            RuntimeOperation::SendText { context, rows, native, .. } => {
                self.runtime_retry_native(*context, rows, native)?;
                self.rt_native_link(*context)?;
                let e = self.parsed_events.parse(&rows[0].source)?;
                let (outcome, body) = self.runtime_request(*context, e.request)?
                    .ok_or(Error::Integrity("missing live request"))?;
                if outcome.event != Some(e.id) || body != HistoryBody::Text(rows[0].text.clone()) {
                    return Err(Error::Integrity("live request correspondence"));
                }
            }
            RuntimeOperation::ReceiveText {
                context,
                rows,
                native,
                ..
            } => {
                self.runtime_retry_native(*context, rows, native)?;
                self.rt_native_link(*context)?;
                let e = self.parsed_events.parse(&rows[0].source)?;
                let admission = self
                    .get(Key::hash(*context, Namespace::Admission, e.id)?)?
                    .ok_or(Error::Integrity("missing live admission"))?;
                if admission.len() != 65
                    || admission[0] != 5
                    || admission[1..33] != e.author
                    || admission[33..] != e.author
                {
                    return Err(Error::Integrity("live admission correspondence"));
                }
            }
            RuntimeOperation::AcceptPending {
                context,
                source,
                head,
                grant,
                admission_author_ref,
                auth,
                ..
            } => self.history2_check_retry(
                *context,
                &HistoryProtocol2Operation::AcceptPending {
                    source: source.clone(),
                    head: *head,
                    grant: *grant,
                    admission_author_ref: *admission_author_ref,
                    auth: auth.clone(),
                },
            )?,
            RuntimeOperation::Acknowledge {
                context, raw, auth, ..
            } => self.history2_check_retry(
                *context,
                &HistoryProtocol2Operation::Acknowledge {
                    receipt_format: 2,
                    receipt_raw: raw.clone(),
                    auth: auth.clone(),
                },
            )?,
            RuntimeOperation::Ready { context, raw, .. } => {
                let ready = read_runtime_ready(raw)?;
                let h = self.rt_head(*context)?;
                if h.ready[usize::from(ready.role)].as_ref() != Some(raw) {
                    return Err(Error::Integrity("Ready retry"));
                }
                self.rt_ready_sources(*context, &h, raw)?;
            }
            RuntimeOperation::Queue {
                context,
                request,
                text,
                ..
            } => {
                if self
                    .runtime_request(*context, *request)?
                    .is_none_or(|(_, old)| old != HistoryBody::Text(text.clone()))
                {
                    return Err(Error::Integrity("queue retry"));
                }
            }
            RuntimeOperation::QueueFile { context, request, attachment, .. } => {
                if self.runtime_request(*context, *request)?.is_none_or(|(_, old)| old != HistoryBody::File(attachment.clone())) {
                    return Err(Error::Integrity("file queue retry"));
                }
            }
            RuntimeOperation::QueueRevision { context, revision, .. } => {
                if self.runtime_request(*context, revision.revision()?.request)?
                    .is_none_or(|(_, old)| old != HistoryBody::Revision(revision.clone()))
                {
                    return Err(Error::Integrity("revision queue retry"));
                }
            }
            RuntimeOperation::RetireRevision { context, request, .. } => {
                if self.terminal_revision(*context, *request)?.is_none() {
                    return Err(Error::Integrity("terminal revision retry"));
                }
            }
            RuntimeOperation::QueueReply { context, request, reply, .. } => {
                if self.runtime_request(*context, *request)?.is_none_or(|(_, old)| old != HistoryBody::Reply(reply.clone())) {
                    return Err(Error::Integrity("reply queue retry"));
                }
            }
            RuntimeOperation::QueueReplyRevision { context, revision, .. } => {
                if self.runtime_request(*context, revision.revision()?.request)?.is_none_or(|(_, old)| old != HistoryBody::ReplyRevision(revision.clone())) {
                    return Err(Error::Integrity("reply revision queue retry"));
                }
            }
            RuntimeOperation::QueueReaction { context, request, intent, .. } => {
                let expected = HistoryBody::Reaction(HistoryReaction::from_intent(intent)?);
                if self.runtime_request(*context, *request)?.is_none_or(|(_, body)| body != expected) {
                    return Err(Error::Conflict);
                }
            }
            RuntimeOperation::RetireReaction { request, .. } => {
                if self.reaction_outcome(*request)?.is_none_or(|outcome| outcome.state != super::reactions::RequestState::Retired) {
                    return Err(Error::Conflict);
                }
            }
            RuntimeOperation::RetireReply { context, request, .. } => {
                if self.terminal_reply(*context, *request)?.is_none() {
                    return Err(Error::Integrity("terminal reply retry"));
                }
            }
            RuntimeOperation::PrepareOffer {
                context,
                selection,
                private,
                ..
            }
            | RuntimeOperation::ReserveGrant {
                context,
                selection,
                private,
                ..
            } => {
                let stored: RuntimeSelection =
                    self.rt_read(*context, b"selection", SELECTION_BYTES)?;
                let raw: Option<Vec<u8>> =
                    self.rt_read(*context, b"pre-native", PRE_NATIVE_BYTES)?;
                if packed(&stored, SELECTION_BYTES)? != packed(selection, SELECTION_BYTES)?
                    || raw.as_ref() != Some(private)
                {
                    return Err(Error::Integrity("pre-session retry"));
                }
                self.rt_native_link(*context)?;
            }
            RuntimeOperation::Locator {
                context, own, raw, ..
            } => {
                let s: RuntimeContextSpec = self.rt_read(*context, b"spec", SPEC_BYTES)?;
                if (if *own { s.own_locator } else { s.peer_locator }).as_ref() != Some(raw) {
                    return Err(Error::Integrity("locator retry"));
                }
            }
            RuntimeOperation::AutoLanPeerHint { context, raw, .. } => {
                let s: RuntimeContextSpec = self.rt_read(*context, b"spec", SPEC_BYTES)?;
                if s.peer_locator.as_ref() != Some(raw) {
                    return Err(Error::Integrity("Auto LAN peer hint retry"));
                }
            }
            RuntimeOperation::RenewConsent { context, raw, .. } => {
                let s: RuntimeContextSpec = self.rt_read(*context, b"spec", SPEC_BYTES)?;
                if s.consent != *raw {
                    return Err(Error::Integrity("consent retry"));
                }
            }
            RuntimeOperation::HistoricalConsent { context, raw, .. } => {
                let s: RuntimeSelection = self.rt_read(*context, b"selection", SELECTION_BYTES)?;
                if s.selected_consent != *raw {
                    return Err(Error::Integrity("historical consent retry"));
                }
            }
            RuntimeOperation::AckProgress {
                context,
                first,
                ids,
                ..
            } => {
                let h = self.rt_head(*context)?;
                if h.ack_next
                    != first
                        .checked_add(ids.len() as u64)
                        .ok_or(Error::Bound("ACK cursor"))?
                {
                    return Err(Error::Integrity("ACK progress retry"));
                }
                self.rt_ack_ids(*context, &h, *first, ids)?;
            }
            RuntimeOperation::PeerHead {
                context,
                next,
                last,
                ..
            } => {
                let h = self.rt_head(*context)?;
                if (h.peer_source_next, h.peer_source_last) != (*next, *last) {
                    return Err(Error::Integrity("peer head retry"));
                }
            }
            RuntimeOperation::Block {
                context,
                reason,
                evidence,
                ..
            } => {
                let saved: Vec<Vec<u8>> = self.rt_read(*context, b"quarantine", 128 * 1024)?;
                if self.rt_head(*context)?.blocked.as_ref() != Some(reason) || saved != *evidence {
                    return Err(Error::Integrity("block retry"));
                }
            }
            RuntimeOperation::Repair {
                context, repair, ..
            } => {
                let saved: Option<(Vec<u8>, Vec<u8>)> =
                    self.rt_read(*context, b"repair-evidence", 4096)?;
                let mut ledger = Vec::new();
                self.root.ledger(*context)?.encode(&mut ledger);
                let request =
                    postcard::to_allocvec(repair).map_err(|_| Error::Bound("repair evidence"))?;
                if saved != Some((request, ledger)) {
                    return Err(Error::Integrity("repair retry evidence"));
                }
                self.rt_native_link(*context)?;
            }
            RuntimeOperation::InstallContext { .. } => {
                return Err(Error::Bound("nested runtime install"));
            }
        }
        Ok(())
    }
    fn rt_native_link(&mut self, c: u8) -> Result<()> {
        let h = self.rt_head(c)?;
        let raw = if h.phase < 3 {
            self.rt_read::<Option<Vec<u8>>>(c, b"pre-native", PRE_NATIVE_BYTES)?
        } else {
            self.get(Key::hash(c, Namespace::Native, [0; 32])?)?
        };
        if h.native_hash != raw.as_ref().map(|b| *blake3::hash(b).as_bytes()) {
            return Err(Error::Integrity("runtime native Head link"));
        }
        Ok(())
    }
    fn rt_ready_sources(&mut self, c: u8, h: &RuntimeHead, raw: &[u8]) -> Result<()> {
        let r = read_runtime_ready(raw)?;
        if h.phase != 3
            || (h.dialog, h.epoch, h.sid.as_ref(), h.mode_ref)
                != (Some(r.d), Some(r.e), Some(&r.sid), Some(r.q))
        {
            return Err(Error::Conflict);
        }
        for role in 0..2 {
            let (source, _) = self.runtime_event(c, role as u8, 0)?;
            if source.id != r.genesis[role] || source.q != r.q {
                return Err(Error::Conflict);
            }
        }
        self.rt_native_link(c)
    }
    fn rt_ack_ids(&mut self, c: u8, h: &RuntimeHead, first: u64, ids: &[Id]) -> Result<()> {
        // A stored checkpoint cannot cover a short page or a different ID.
        self.tree.enable_read_reuse();
        let count = self.visit_receipts(c, 1 - h.role, first, ids.len(), |n, actual, _| {
            if actual != ids[(n - first) as usize] {
                return Err(Error::Conflict);
            }
            Ok(())
        })?;
        if count != ids.len() {
            return Err(Error::Integrity("missing ACK receipt"));
        }
        Ok(())
    }
    pub(super) fn runtime_apply_operation(
        &mut self,
        op: RuntimeOperation,
        checked: Option<CheckedContext>,
    ) -> Result<()> {
        let (mut p, checked_head) = match checked {
            Some(checked) if op.context_fence().map(|(c, _)| c) == Some(checked.context) => {
                (checked.profile, Some(checked.head))
            }
            Some(_) => return Err(Error::Integrity("runtime check scope")),
            None => (self.runtime_profile()?, None),
        };
        if let RuntimeOperation::PinAuthority {
            account,
            revision,
            raw,
            expected_policy,
        } = op
        {
            if p.policy_generation != expected_policy {
                return Err(Error::StaleGeneration);
            }
            let (old_revision, old_raw) = if account == p.account {
                (p.enrollment.authority_revision, &p.enrollment.authority)
            } else {
                let pin = p
                    .peer
                    .as_ref()
                    .filter(|pin| pin.account == account)
                    .ok_or(Error::OwnerMismatch)?;
                (pin.revision, &pin.authority)
            };
            if revision < old_revision || (revision == old_revision && *old_raw != raw) {
                return Err(Error::Conflict);
            }
            if revision == old_revision {
                return Ok(());
            }
            if account == p.account {
                p.enrollment.authority_revision = revision;
                p.enrollment.authority = raw;
            } else {
                let pin = p.peer.as_mut().ok_or(Error::OwnerMismatch)?;
                pin.revision = revision;
                pin.authority = raw;
            }
            p.policy_generation = p
                .policy_generation
                .checked_add(1)
                .ok_or(Error::Bound("policy generation"))?;
            let affected = if account == p.account {
                0..self.root.context_count() as u8
            } else {
                let base = self.runtime_scope.map_or(0, |c| c / 2 * 2);
                base..base + 2
            };
            for c in affected {
                if self.get(key(c, b"spec")?)?.is_some() {
                    let mut h = self.rt_head(c)?;
                    h.generation = h
                        .generation
                        .checked_add(1)
                        .ok_or(Error::Bound("context generation"))?;
                    self.runtime_put(c, b"head", &h, HEAD_BYTES)?;
                }
            }
            return self.runtime_put_key(profile_key()?, &p, PROFILE_BYTES);
        }
        let (c, fence) = op.context_fence().ok_or(Error::Bound("runtime purpose"))?;
        let fence = fence.clone();
        let mut h = match checked_head {
            Some(head) => head,
            None => self.rt_head(c)?,
        };
        let mut spec: RuntimeContextSpec = self.rt_read(c, b"spec", SPEC_BYTES)?;
        let locator_purpose = match &op {
            RuntimeOperation::Locator { own: true, .. } => Some(LocatorPurpose::Own),
            RuntimeOperation::Locator { own: false, .. } => Some(LocatorPurpose::ManualPeer),
            RuntimeOperation::AutoLanPeerHint { .. } => Some(LocatorPurpose::AutoLanPeerHint),
            _ => None,
        };
        let inline = matches!(&op, RuntimeOperation::SendText { .. });
        let sending = inline || matches!(&op, RuntimeOperation::Materialize { .. });
        let live_text = matches!(&op, RuntimeOperation::ReceiveText { .. });
        match op {
            RuntimeOperation::RenewConsent {
                expected_ref, raw, ..
            } => {
                if spec.consent == raw {
                    return Ok(());
                }
                if history_types::hash_parts(b"kg:od2:consent\0", &[&spec.consent]) != expected_ref
                {
                    return Err(Error::Conflict);
                }
                spec.consent = raw;
                self.runtime_put(c, b"spec", &spec, SPEC_BYTES)?;
                p.policy_generation = p
                    .policy_generation
                    .checked_add(1)
                    .ok_or(Error::Bound("policy generation"))?;
            }
            RuntimeOperation::Locator { raw, .. }
            | RuntimeOperation::AutoLanPeerHint { raw, .. } => {
                let purpose = locator_purpose.ok_or(Error::Integrity("locator purpose"))?;
                let own = matches!(purpose, LocatorPurpose::Own);
                let loc = read_runtime_locator(&raw)?;
                let role = usize::from(if own { h.role } else { 1 - h.role });
                if loc.c != h.context
                    || loc.cert != spec.certs[role]
                    || loc.peer_cert != spec.certs[1 - role]
                    || loc.not_before >= loc.expires
                    || match purpose {
                        LocatorPurpose::Own | LocatorPurpose::ManualPeer => {
                            fence.wall < loc.not_before || fence.wall >= loc.expires
                        }
                        LocatorPurpose::AutoLanPeerHint => false,
                    }
                {
                    return Err(Error::Conflict);
                }
                let (revision, stored) = if own {
                    (&mut spec.own_locator_revision, &mut spec.own_locator)
                } else {
                    (&mut spec.peer_locator_revision, &mut spec.peer_locator)
                };
                if loc.revision < *revision
                    || (loc.revision == *revision && stored.as_ref() != Some(&raw))
                {
                    return Err(Error::Conflict);
                }
                if stored.as_ref() == Some(&raw) {
                    return Ok(());
                }
                if own
                    && loc.revision
                        != revision
                            .checked_add(1)
                            .ok_or(Error::Bound("locator revision"))?
                {
                    return Err(Error::Conflict);
                }
                *revision = loc.revision;
                *stored = Some(raw);
                self.runtime_put(c, b"spec", &spec, SPEC_BYTES)?;
            }
            RuntimeOperation::HistoricalConsent { raw, .. } => {
                let mut s: RuntimeSelection = self.rt_read(c, b"selection", SELECTION_BYTES)?;
                if s.selected_consent == raw {
                    return Ok(());
                }
                if h.phase != 0 || !s.offer.is_empty() || !s.proof.is_empty() {
                    return Err(Error::Conflict);
                }
                s.selected_consent = raw;
                self.runtime_put(c, b"selection", &s, SELECTION_BYTES)?;
            }
            RuntimeOperation::PrepareOffer {
                selection, private, ..
            } => {
                if h.role != 0 || h.phase != 0 {
                    return Err(Error::Conflict);
                }
                let offer = read_runtime_offer(&selection.offer)?;
                if offer.c != h.context
                    || offer.certs != spec.certs
                    || selection.initial_pair.is_empty()
                    || selection.selected_consent != spec.consent
                    || !selection.grant.is_empty()
                    || !selection.proof.is_empty()
                {
                    return Err(Error::Conflict);
                }
                h.phase = 1;
                h.offer = Some(offer.id);
                h.native_hash = Some(*blake3::hash(&private).as_bytes());
                h.native_generation = h
                    .native_generation
                    .checked_add(1)
                    .ok_or(Error::Bound("native generation"))?;
                self.runtime_put(c, b"selection", &selection, SELECTION_BYTES)?;
                self.runtime_put(c, b"pre-native", &Some(private), PRE_NATIVE_BYTES)?;
            }
            RuntimeOperation::ReserveGrant {
                selection, private, ..
            } => {
                if h.role != 1 || h.phase != 0 || selection.initial_pair.is_empty() {
                    return Err(Error::Conflict);
                }
                let proof = self.rt_selection_check(c, &selection, &spec)?;
                h.phase = 2;
                h.offer = Some(proof.offer);
                h.grant = Some(proof.grant);
                h.dialog = Some(proof.d);
                h.epoch = Some(proof.e);
                h.mode_ref = Some(proof.q);
                h.native_hash = Some(*blake3::hash(&private).as_bytes());
                h.native_generation = h
                    .native_generation
                    .checked_add(1)
                    .ok_or(Error::Bound("native generation"))?;
                self.runtime_put(c, b"selection", &selection, SELECTION_BYTES)?;
                self.runtime_put(c, b"pre-native", &Some(private), PRE_NATIVE_BYTES)?;
            }
            RuntimeOperation::Genesis {
                selection, steps, ..
            } => {
                if h.blocked.is_some() || !(1..=3).contains(&h.phase) {
                    return Err(Error::PolicyRejected("NeedHandshake/Blocked"));
                }
                let proof = self.rt_selection_check(c, &selection, &spec)?;
                let old: RuntimeSelection = self.rt_read(c, b"selection", SELECTION_BYTES)?;
                if h.offer != Some(proof.offer)
                    || old.offer != selection.offer
                    || old.selected_consent != selection.selected_consent
                    || old.initial_pair != selection.initial_pair
                    || (h.phase >= 2
                        && (old.grant != selection.grant || old.proof != selection.proof))
                {
                    return Err(Error::Conflict);
                }
                let first = read_event2(&steps[0].row.source)?;
                if first.scope.context != h.context
                    || first.scope.dialog != proof.d
                    || first.scope.epoch != proof.e
                    || first.q != proof.q
                {
                    return Err(Error::Conflict);
                }
                if h.phase < 3 {
                    if first.role != 0
                        || (h.role == 0 && steps.len() != 1)
                        || (h.role == 1 && steps.len() != 2)
                    {
                        return Err(Error::Conflict);
                    }
                    if !self.bind_scoped_epoch_session(c, first.scope.epoch, &selection.proof, &first.scope.session_id)? {
                        self.history2_apply(
                        c,
                        HistoryProtocol2Operation::Init {
                            init: HistoryInit {
                                scope: first.scope.clone(),
                                own_role: h.role,
                            },
                            binding: HistoryProtocol2Binding {
                                proof: selection.proof.clone(),
                                author_slots: if h.role == 0 {
                                    [0, self.root.peer_author(c)?]
                                } else {
                                    [self.root.peer_author(c)?, 0]
                                },
                            },
                        },
                        )?;
                    }
                } else if h.role != 0
                    || steps.len() != 1
                    || first.role != 1
                    || h.sid.as_ref() != Some(&first.scope.session_id)
                {
                    return Err(Error::Conflict);
                }
                for (index, step) in steps.iter().enumerate() {
                    let e = read_event2(&step.row.source)?;
                    let position = self.runtime_position(c, e.role, 0)?;
                    if e.n != 0
                        || e.role
                            != if steps.len() == 2 {
                                index as u8
                            } else {
                                first.role
                            }
                        || self.get(history::lane(c, e.role, position)?)?.is_some()
                    {
                        return Err(Error::Conflict);
                    }
                    if e.role == h.role {
                        if e.sequence != p.next_author_sequence {
                            return Err(Error::Conflict);
                        }
                        p.next_author_sequence = p
                            .next_author_sequence
                            .checked_add(1)
                            .ok_or(Error::Bound("author sequence"))?;
                    }
                    if e.role != h.role {
                        // The first remote source is also part of the durable
                        // prefix, even if this peer has never sent a message.
                        h.observe_peer_source(1, Some(e.id))?;
                    }
                    self.history2_apply(
                        c,
                        HistoryProtocol2Operation::Genesis {
                            row: step.row.clone(),
                            native: step.native.clone(),
                        },
                    )?;
                }
                h.phase = 3;
                h.grant = Some(proof.grant);
                h.dialog = Some(proof.d);
                h.epoch = Some(proof.e);
                h.mode_ref = Some(proof.q);
                h.sid = Some(first.scope.session_id);
                h.native_hash = Some(
                    *blake3::hash(&steps.last().ok_or(Error::Conflict)?.native.after_blob)
                        .as_bytes(),
                );
                h.native_generation = h
                    .native_generation
                    .checked_add(1)
                    .ok_or(Error::Bound("native generation"))?;
                self.runtime_put(c, b"pre-native", &Option::<Vec<u8>>::None, PRE_NATIVE_BYTES)?;
                self.runtime_put(c, b"selection", &selection, SELECTION_BYTES)?;
            }
            RuntimeOperation::Ready { raw, .. } => {
                if h.blocked.is_some() {
                    return Err(Error::PolicyRejected("Blocked"));
                }
                let r = read_runtime_ready(&raw)?;
                self.rt_ready_sources(c, &h, &raw)?;
                if let Some(old) = &h.ready[usize::from(r.role)] {
                    return if *old == raw {
                        Ok(())
                    } else {
                        Err(Error::Conflict)
                    };
                }
                h.ready[usize::from(r.role)] = Some(raw);
                h.active = h.ready.iter().all(Option::is_some);
            }
            RuntimeOperation::Queue { request, text, .. } => {
                if h.phase != 3 || h.blocked.is_some() {
                    return Err(Error::PolicyRejected("NeedHandshake/Blocked"));
                }
                self.runtime_queue_body(c, &p, h.role, request, HistoryBody::Text(text))?;
                if let Some(slot) = scoped_contacts::ScopedSlot::from_tag(c) {
                    // QueueAccept only inserts request/queue rows. Its immutable
                    // profile has no sequence change until Materialize.
                    self.rt_save_head(c, h)?;
                    return self.finish_scoped_queue_clock(slot, fence.wall);
                }
            }
            RuntimeOperation::QueueFile { request, attachment, .. } => {
                Self::rt_active(&h)?;
                if !self.root.layout.supports_attachments() {
                    return Err(Error::UnsupportedRuntimeProfile);
                }
                self.consume_file_draft(c, request, &attachment)?;
                self.runtime_queue_body(c, &p, h.role, request, HistoryBody::File(attachment))?;
            }
            RuntimeOperation::QueueRevision { revision, .. } => {
                Self::rt_active(&h)?;
                let intent = revision.revision()?;
                if self.runtime_request(c, intent.request)?.is_none() {
                    if !self.check_direct_revision(c, &spec, &h, &intent, h.role)? { return Err(Error::Conflict); }
                    self.reserve_direct_revision(c, &intent)?;
                    self.require_revisions(super::revisions::Location::Contact(c), [0; 32])?;
                }
                self.runtime_queue_body(c, &p, h.role, intent.request, HistoryBody::Revision(revision))?;
            }
            RuntimeOperation::RetireRevision { request, sequence, .. } => {
                Self::rt_active(&h)?;
                self.retire_direct_revision(c, &h, request, sequence)?;
            }
            RuntimeOperation::QueueReply { request, reply, .. } => {
                Self::rt_active(&h)?;
                if self.runtime_request(c, request)?.is_none() {
                    self.check_direct_reply_target(c, &spec, &h, reply.reply()?.target, true)?.ok_or(Error::Conflict)?;
                }
                self.runtime_queue_body(c, &p, h.role, request, HistoryBody::Reply(reply))?;
            }
            RuntimeOperation::QueueReaction { request, intent, .. } => {
                Self::rt_active(&h)?;
                let domain = super::reactions::direct_domain(&spec, &h)?;
                let outcome = self.reaction_outcome(request)?.ok_or(Error::Conflict)?;
                if outcome.command.slot.domain != domain || outcome.command.slot.actor != spec.certs[usize::from(h.role)]
                    || outcome.command.intent != intent || outcome.state != super::reactions::RequestState::Desired
                    || !self.check_direct_reaction_target(c, &spec, &h, intent)? {
                    return Err(Error::Conflict);
                }
                self.runtime_queue_body(c, &p, h.role, request, HistoryBody::Reaction(HistoryReaction::from_intent(&intent)?))?;
                self.set_reaction_request_state(request, super::reactions::RequestState::Queued)?;
            }
            RuntimeOperation::RetireReaction { request, sequence, .. } => {
                Self::rt_active(&h)?;
                let Some((receipt, HistoryBody::Reaction(reaction))) = self.runtime_request(c, request)? else {
                    return Err(Error::Conflict);
                };
                if receipt.event.is_some() || receipt.queue_sequence != sequence
                    || self.check_direct_reaction_target(c, &spec, &h, reaction.intent()?)? {
                    return Err(Error::Conflict);
                }
                self.remove(Key::ordinal(c, Namespace::Queue, sequence)?)?;
                self.set_reaction_request_state(request, super::reactions::RequestState::Retired)?;
            }
            RuntimeOperation::RetireReply { request, sequence, .. } => {
                Self::rt_active(&h)?;
                self.retire_direct_reply(c, &spec, &h, request, sequence)?;
            }
            RuntimeOperation::QueueReplyRevision { revision, .. } => {
                Self::rt_active(&h)?;
                if !self.root.layout.replies() { return Err(Error::UnsupportedRuntimeProfile); }
                let intent = revision.revision()?;
                if self.runtime_request(c, intent.request)?.is_none() {
                    if !self.check_direct_revision_kind(c, &spec, &h, &intent, h.role, true)? { return Err(Error::Conflict); }
                    self.reserve_direct_revision(c, &intent)?;
                }
                self.runtime_queue_body(c, &p, h.role, intent.request, HistoryBody::ReplyRevision(revision))?;
            }
            RuntimeOperation::Materialize { rows, native, .. }
            | RuntimeOperation::SendText { rows, native, .. }
            | RuntimeOperation::Drain { rows, native, .. }
            | RuntimeOperation::ReceiveText { rows, native, .. } => {
                Self::rt_active(&h)?;
                let role = self.parsed_events.parse(&rows[0].source)?.role;
                if role != if sending { h.role } else { 1 - h.role } {
                    return Err(Error::Conflict);
                }
                for row in &rows {
                    let e = self.parsed_events.parse(&row.source)?;
                    if e.n == 0 || !is_user_event(e.kind) || e.role != role {
                        return Err(Error::Conflict);
                    }
                    if inline {
                        self.stage_live_queue(c, &p, role, e.request, &row.text)?;
                    }
                    if !sending {
                        self.check_retained_legacy_event(c, h.role, &e)?;
                        // Only the staged head changes here. TextBatch must still
                        // verify every row and commit history and receipts together.
                        h.observe_peer_source(
                            e.n.checked_add(1).ok_or(Error::Bound("peer source cursor"))?,
                            Some(e.id),
                        )?;
                    }
                    if live_text {
                        // Do not skip credit reservation, evidence capture, or the
                        // ordinary TextBatch checks. The staged ticket is consumed
                        // below, before any dirty page is published.
                        if self.root.ledger(c)?.pending_status() != (0, false) {
                            return Err(Error::Conflict);
                        }
                        let auth = row
                            .auth
                            .iter()
                            .filter(|a| a.id == e.author)
                            .cloned()
                            .collect();
                        self.history2_apply(
                            c,
                            HistoryProtocol2Operation::AcceptPending {
                                source: row.source.clone(),
                                head: false,
                                grant: None,
                                admission_author_ref: e.author,
                                auth,
                            },
                        )?;
                    }
                    if e.role == h.role {
                        if e.sequence != p.next_author_sequence {
                            return Err(Error::Conflict);
                        }
                        p.next_author_sequence = p
                            .next_author_sequence
                            .checked_add(1)
                            .ok_or(Error::Bound("author sequence"))?;
                    }
                    if let Some(reaction) = row.reaction {
                        if e.kind != kilogram_protocol::reactions_v1::DIRECT_KIND {
                            return Err(Error::Conflict);
                        }
                        let domain = super::reactions::direct_domain(&spec, &h)?;
                        let actor = spec.certs[usize::from(role)];
                        let valid = self.check_direct_reaction_target(c, &spec, &h, reaction.intent)?;
                        if sending && !valid {
                            return Err(Error::Conflict);
                        }
                        self.apply_reaction(domain, actor, None, e.request, e.id, reaction, valid)?;
                        if sending {
                            self.set_reaction_request_state(e.request, super::reactions::RequestState::Materialized(e.id))?;
                        }
                    }
                    if let Some(revision) = &row.revision {
                        let intent = revision.revision()?;
                        if intent.request != e.request || !kilogram_protocol::replies_v1::is_revision_kind(e.kind) {
                            return Err(Error::Conflict);
                        }
                        let reply_revision = e.kind == kilogram_protocol::replies_v1::DIRECT_REVISION_KIND;
                        let available = self.check_direct_revision_kind(c, &spec, &h, &intent, role, reply_revision)?;
                        self.require_revisions(super::revisions::Location::Contact(c), [0; 32])?;
                        let location = super::revisions::Location::Contact(c);
                        let outcome = if available {
                            self.apply_revision_version(location, e.id, &intent, None, None, sending)?
                        } else if sending { return Err(Error::Conflict); }
                        else { super::revisions::Outcome::Waiting };
                        self.remember_revision_outcome(location, e.id, outcome)?;
                        if sending {
                            self.release_direct_revision(c, &intent)?;
                        }
                    }
                }
                self.history2_apply(
                    c,
                    HistoryProtocol2Operation::TextBatch {
                        rows,
                        native: native.clone(),
                    },
                )?;
                if self.root.layout.supports_revisions() {
                    self.reconcile_direct_revision_dependencies(c, &spec, &h)?;
                }
                h.native_hash = Some(*blake3::hash(&native.after_blob).as_bytes());
                h.native_generation = h
                    .native_generation
                    .checked_add(1)
                    .ok_or(Error::Bound("native generation"))?;
            }
            RuntimeOperation::AcceptPending {
                source,
                head,
                grant,
                admission_author_ref,
                auth,
                ..
            } => {
                Self::rt_active(&h)?;
                self.check_retained_legacy_event(c, h.role, &read_event2(&source)?)?;
                let before = self.root.roots.clone();
                self.history2_apply(
                    c,
                    HistoryProtocol2Operation::AcceptPending {
                        source,
                        head,
                        grant,
                        admission_author_ref,
                        auth,
                    },
                )?;
                if self.root.roots == before {
                    return Ok(());
                }
            }
            RuntimeOperation::Acknowledge { raw, auth, .. } => {
                Self::rt_active(&h)?;
                let before = self.root.roots.clone();
                let reaction = if self.root.layout.reactions() {
                    let fields = history::protocol2::source::read_receipt2(&raw)?;
                    self.reaction_request_for_event(fields.event)?.map(|request| (request, fields.event))
                } else { None };
                self.history2_apply(
                    c,
                    HistoryProtocol2Operation::Acknowledge {
                        receipt_format: 2,
                        receipt_raw: raw,
                        auth,
                    },
                )?;
                if self.root.roots == before {
                    return Ok(());
                }
                if let Some((request, event)) = reaction {
                    self.set_reaction_request_state(request, super::reactions::RequestState::Delivered(event))?;
                }
            }
            RuntimeOperation::Repair { repair, .. } => {
                Self::rt_active(&h)?;
                let before = self.root.ledger.clone();
                let request =
                    postcard::to_allocvec(&repair).map_err(|_| Error::Bound("repair evidence"))?;
                let repair = match repair {
                    HistoryRepair::Grant { id, start, end } => HistoryRepair::Grant {
                        id,
                        start: self.runtime_position(c, 1 - h.role, start)?,
                        end: self.runtime_position(c, 1 - h.role, end)?,
                    },
                    other => other,
                };
                self.history_apply(c, HistoryOperation::RepairCredit(repair))?;
                if self.root.ledger == before {
                    return Ok(());
                }
                let mut ledger = Vec::new();
                self.root.ledger(c)?.encode(&mut ledger);
                self.runtime_put(c, b"repair-evidence", &Some((request, ledger)), 4096)?;
            }
            RuntimeOperation::AckProgress { first, ids, .. } => {
                Self::rt_active(&h)?;
                self.rt_ack_ids(c, &h, first, &ids)?;
                let next = first
                    .checked_add(ids.len() as u64)
                    .ok_or(Error::Bound("ACK progress"))?;
                if next <= h.ack_next {
                    return Ok(());
                }
                if first != h.ack_next {
                    return Err(Error::Conflict);
                }
                h.ack_next = next;
            }
            RuntimeOperation::PeerHead { next, last, .. } => {
                if !h.observe_peer_source(next, last)? {
                    return Ok(());
                }
            }
            RuntimeOperation::Block {
                reason, evidence, ..
            } => {
                if let Some(old) = &h.blocked {
                    let saved: Vec<Vec<u8>> = self.rt_read(c, b"quarantine", 128 * 1024)?;
                    return if *old == reason && saved == evidence {
                        Ok(())
                    } else {
                        Err(Error::Conflict)
                    };
                }
                self.runtime_put(c, b"quarantine", &evidence, 128 * 1024)?;
                h.blocked = Some(reason);
            }
            RuntimeOperation::InstallContext { .. } | RuntimeOperation::PinAuthority { .. } => {
                return Err(Error::Bound("runtime purpose"));
            }
        }
        self.rt_finish(c, h, &mut p, &fence)
    }
}
