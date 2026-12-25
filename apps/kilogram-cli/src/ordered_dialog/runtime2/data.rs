use super::*;
use kilogram_protocol::attachments_v1::{FILE_KIND, FileEvent1, FileScope};
use kilogram_protocol::{reactions_v1 as reactions, replies_v1 as replies};
use kilogram_protocol::revisions_v1 as revisions;
use kilogram_ratchet::ordered_v2::{self as guard, Seen, SeenObservation};
use native::Native2;
use owner::{Owner2, Purpose2, ScopedTextTurn};
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroizing;

pub(super) struct SendInput2<'a> {
    pub credential: &'a wire::RootVerifiedCredential,
    pub sequence: u64,
    pub request: [u8; 16],
    pub body: db::HistoryBody,
}
/// At most four authenticated trial results. Discarded on every batch exit;
/// these observations never become an accepted source/checkpoint before commit.
#[cfg_attr(test, derive(Clone))]
pub(super) struct TrialView2 {
    pub context: u8,
    pub seen: BTreeMap<(u8, Id), Seen>,
    parents: BTreeSet<Id>,
}
impl TrialView2 {
    fn new(context: u8) -> Self {
        Self {
            context,
            seen: BTreeMap::new(),
            parents: BTreeSet::new(),
        }
    }
}
enum Incoming2 {
    Pending(u64, db::PendingView),
    Live(wire::VerifiedEvent2, wire::RootVerifiedCredential),
}

impl Owner2 {
    #[cfg(test)]
    pub(super) fn trial_pagination_retractions(
        &mut self,
        context: u8,
        original: revisions::Original,
        predecessor: Id,
    ) -> Result<Vec<wire::ParsedEvent2>> {
        // Local disposable author produces three authentic sibling originals.
        // Their wire ordinals are sequential and only the receiver persists them.
        let (snapshot, current) = self.require(context, false)?;
        let selected = self.selected(&snapshot)?;
        let mut native = self.native(context, &snapshot)?;
        let mut observations = TrialView2::new(context);
        let mut tail = Vec::new();
        ensure!(self.trial_view.is_none(), "Nested pagination trial");
        let result = (|| {
            for index in 0..3u8 {
                let mut selected_event = None;
                for marker in 1..=64 {
                    let mut request = [197 + index; 16];
                    request[0] = marker;
                    let intent = revisions::Revision {
                        original, predecessor, version: revisions::MAX_EDITS + 1, request,
                        edit_stamp: [198 + index; 32], audience: None,
                        operation: revisions::Operation::Retract,
                    };
                    let mut candidate = native.fork();
                    self.trial_view = Some(observations.clone());
                    let (event, _) = self.trial_send(context, &snapshot, &mut candidate, &selected,
                        &snapshot.selection, SendInput2 {
                            credential: &current.peers[usize::from(snapshot.head.role)],
                            sequence: snapshot.profile.next_author_sequence + u64::from(index),
                            request, body: db::HistoryBody::Revision(db::HistoryRevision::from_revision(&intent)?),
                        })?;
                    let seen = self.trial_view.take().context("Pagination trial observations")?;
                    if (event.id()[0] >= 128) == (index == 0) {
                        observations = seen;
                        native = candidate;
                        selected_event = Some(event);
                        break;
                    }
                }
                tail.push(selected_event.context("Bounded sibling ordering fixture")?);
            }
            Ok(tail)
        })();
        self.trial_view = None;
        result
    }

    fn trial_parent(&mut self, c: u8, id: Id) -> Result<bool> {
        let _timing = timing::span(timing::Metric::ParentRead);
        if let Some(view) = &self.trial_view {
            ensure!(view.context == c, "trial parent context");
            if view.parents.contains(&id) {
                return Ok(true);
            }
        }
        Ok(self.repository.history_has_parent(c, id)?)
    }
    fn record_trial(&mut self, event: &wire::ParsedEvent2, seen: SeenObservation) -> Result<()> {
        if let Some(view) = &mut self.trial_view {
            ensure!(view.parents.len() < 4, "native trial batch cap");
            let meta = event.meta();
            let observed = match seen {
                SeenObservation::Present(seen) => seen,
                SeenObservation::Absent => Seen {
                    generation: meta.expected.g,
                    first: event.id(),
                },
            };
            view.seen.insert((meta.role, meta.key), observed);
            view.parents.insert(event.id());
        }
        Ok(())
    }
    fn trial_number(&self) -> u8 {
        self.trial_view
            .as_ref()
            .map_or(1, |view| view.parents.len() as u8 + 1)
    }
    pub(super) fn trial_send(
        &mut self,
        c: u8,
        s: &db::RuntimeSnapshot,
        private: &mut Native2,
        selected: &wire::StaticSelection2,
        chosen: &db::RuntimeSelection,
        input: SendInput2<'_>,
    ) -> Result<(wire::ParsedEvent2, db::HistoryReadable2)> {
        let _timing = timing::span(timing::Metric::TrialSend);
        let SendInput2 {
            credential,
            sequence,
            mut request,
            body,
        } = input;
        let g = private.guard()?;
        let n = g.own().next;
        let reaction = if let db::HistoryBody::Reaction(intent) = &body {
            let domain = self.direct_reaction_domain(s)?;
            Some(reactions::Body {
                step: self.repository.reaction_next_step(domain, credential.cert_ref())?,
                intent: intent.intent()?,
            })
        } else {
            None
        };
        let (kind, text, attachment, revision, reply) = match body {
            db::HistoryBody::Text(text) => (3, text, None, None, None),
            db::HistoryBody::File(file) => (FILE_KIND, String::new(), Some(file), None, None),
            db::HistoryBody::Revision(revision) => (revisions::DIRECT_KIND, String::new(), None, Some(revision), None),
            db::HistoryBody::Reaction(_) => (reactions::DIRECT_KIND, String::new(), None, None, None),
            db::HistoryBody::Reply(reply) => (replies::DIRECT_KIND, String::new(), None, None, Some(reply)),
            db::HistoryBody::ReplyRevision(revision) => (replies::DIRECT_REVISION_KIND, String::new(), None, Some(revision), None),
        };
        ensure!(n > 0 || kind == 3, "Application requires completed genesis");
        let kind = if n == 0 { s.head.role + 1 } else { kind };
        if n == 0 {
            let id = if s.head.role == 0 {
                selected.proof().proof().offer_id()
            } else {
                selected.proof().proof().grant_id()
            }
            .context("selected control")?;
            request.copy_from_slice(&id[..16]);
        }
        let mut parents = Vec::with_capacity(2);
        if n > 1 {
            parents.extend(g.own().last);
        }
        if n > 0 && g.peer().next > 1 {
            parents.extend(g.peer().last);
        }
        parents.sort();
        parents.dedup();
        let core = wire::Core2 {
            c: s.head.context,
            d: selected.d(),
            e: selected.e(),
            sid: selected.sid().context("SID")?.to_owned(),
            role: s.head.role,
            n,
            previous: g.own().last,
            sequence,
            kind,
            request,
            parents,
            expected: g.expected_send()?,
            author_auth: credential.reference(),
            q: selected.proof().q(),
        };
        let payload = Zeroizing::new(match kind {
            1 => {
                let offer = wire::ParsedControl2::parse(&chosen.offer)?;
                let grant = wire::ParsedControl2::parse(&chosen.grant)?;
                a([
                    b(offer.id()),
                    b(grant.id()),
                    offer.body().fields(8)?[3].clone(),
                    a(private
                        .session
                        .as_ref()
                        .context("session")?
                        .keys()
                        .iter()
                        .map(b)),
                ])
            }
            2 => {
                let offer = wire::ParsedControl2::parse(&chosen.offer)?;
                let grant = wire::ParsedControl2::parse(&chosen.grant)?;
                a([
                    b(offer.id()),
                    b(grant.id()),
                    b(core.sid.as_bytes()),
                    b(g.peer().first.context("A0 first")?),
                ])
            }
            FILE_KIND => {
                let file = attachment.as_ref().context("missing file body")?.event(core.c)?;
                check_file_scope(s, &file, core.role)?;
                self.verify_file_event(s, &file)?;
                (*file.payload()).clone()
            }
            revisions::DIRECT_KIND | replies::DIRECT_REVISION_KIND => a([b(revision.as_ref().context("missing revision body")?.as_bytes())]),
            reactions::DIRECT_KIND => reaction.context("missing reaction body")?.value()?,
            replies::DIRECT_KIND => reply.as_ref().context("missing reply body")?.reply()?.value()?,
            _ => a([b(text.as_bytes())]),
        });
        let plain = Zeroizing::new(wire::inner2(&core, (*payload).clone())?);
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("inner");
        let expected = guard::EventMeta {
            role: core.role,
            n,
            previous: core.previous,
            sequence,
            kind,
            native_kind: u8::from(kind != 1),
            key: [0; 32],
            index: core.expected.index,
            expected: core.expected.clone(),
        };
        let step = g.preflight_send(&expected, s.root_generation, s.head.native_generation)?;
        // This synchronous trial cannot mutate the repository or the
        // batch observation until record_trial below. Keep the exact
        // preflight answer for a continuation, never for a rotated key.
        let continuation = if !g.rotate_due() && n > 0 {
            let own = g.own();
            let mut meta = expected.clone();
            meta.key = own.key.context("own key")?;
            let observed = self.seen(c, s, &meta)?;
            ensure!(
                observed == SeenObservation::Present(Seen {
                        generation: own.g,
                        first: own.first.context("own first")?
                    }),
                "own continuation Seen"
            );
            Some((meta.role, meta.key, observed))
        } else {
            None
        };
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("seen_before");
        self.stats.packet_attempts += 1;
        let line = format!(
            "od2_native_attempt pid={} attempt={} context={c} role={} n={n} encrypt=1\n",
            std::process::id(),
            self.stats.packet_attempts,
            s.head.role
        );
        eprint!("{line}");
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("encrypt_begin");
        let packet = {
            let _timing = timing::span(timing::Metric::NativeEncrypt);
            private
                .session
                .as_mut()
                .context("session")?
                .encrypt(&plain)?
        };
        hooks::after_native_trial(c, self.trial_number())?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("encrypted");
        let event = self.repository.event_signatures().sign_local(
            core, &packet, self.context_device(c)?,
        )?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("signed");
        let line = format!(
            "od2_packet_header context={c} encrypt=1 n={} g={} index={} id={}\n",
            n,
            event.core().expected.g,
            event.meta().index,
            hex(&event.id())
        );
        eprint!("{line}");
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("verify_begin");
        let verified = event
            .clone()
            .verify_using(selected, credential, Some(self.repository.event_signatures()))?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("outer_verified");
        verified.verify_inner(&plain)?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("verified");
        let meta = event.meta();
        let seen = match continuation {
            Some((role, key, answer)) if role == meta.role && key == meta.key
                && s.context_ordinal == c && s.root_generation == self.repository.generation() => answer,
            _ => self.seen(c, s, &meta)?,
        };
        private.guard_mut()?.apply(step, &meta, event.id(), seen)?;
        self.record_trial(&event, seen)?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("guarded");
        Ok((
            event.clone(),
            db::HistoryReadable2 {
                source: event.raw().to_vec(),
                text,
                auth: auth(&[credential]),
                readable_author_ref: credential.reference(),
                receiver_receipt: None,
                attachment,
                revision,
                reply,
                reaction,
            },
        ))
    }
    pub(super) fn trial_receive(
        &mut self,
        c: u8,
        s: &db::RuntimeSnapshot,
        private: &mut Native2,
        selected: &wire::StaticSelection2,
        chosen: &db::RuntimeSelection,
        verified: &wire::VerifiedEvent2,
    ) -> Result<(db::HistoryBody, Option<reactions::Body>)> {
        self.receive_if_ready(c, s, private, selected, chosen, verified)?
            .context("NeedParent")
    }

    fn receive_if_ready(
        &mut self,
        c: u8,
        s: &db::RuntimeSnapshot,
        private: &mut Native2,
        selected: &wire::StaticSelection2,
        chosen: &db::RuntimeSelection,
        verified: &wire::VerifiedEvent2,
    ) -> Result<Option<(db::HistoryBody, Option<reactions::Body>)>> {
        let _timing = timing::span(timing::Metric::TrialReceive);
        let event = verified.event();
        let meta = event.meta();
        let parents = &event.core().parents;
        if parents.len() == 2 && self.trial_view.as_ref().is_none_or(|view| {
            view.context == c && view.parents.is_empty()
        }) {
            let _timing = timing::span(timing::Metric::ParentRead);
            if !self.repository.history_has_parents(c, parents)? {
                return Ok(None);
            }
        } else {
            for parent in parents {
                if !self.trial_parent(c, *parent)? {
                    return Ok(None);
                }
            }
        }
        let seen = self.seen(c, s, &meta)?;
        let step = private.guard()?.preflight_receive(
            &meta,
            seen,
            s.root_generation,
            s.head.native_generation,
        )?;
        self.stats.packet_attempts += 1;
        let line = format!(
            "od2_native_attempt pid={} attempt={} context={c} role={} n={} decrypt=1\n",
            std::process::id(),
            self.stats.packet_attempts,
            meta.role,
            meta.n
        );
        eprint!("{line}");
        let plain = Zeroizing::new({
            let _timing = timing::span(timing::Metric::NativeDecrypt);
            if let Some(session) = &mut private.session {
                session.decrypt(&event.packet())?
            } else {
                ensure!(
                    s.head.phase == 2 && s.head.role == 1 && meta.n == 0 && meta.kind == 1,
                    "inbound constructor phase"
                );
                let packet = event.packet();
                let keys = packet.header()?.prekey_keys.context("Init prekey")?;
                let r = private.reservation.context("reserved OTK")?;
                ensure!(r.2 == keys[2] && r.3 == 0, "OTK selection");
                let (session, plain) = private.account.inbound(keys[0], &packet)?;
                eprintln!("od2_session_constructor context={c} role=1");
                ensure!(
                    session.keys() == keys && session.sid() == event.core().sid,
                    "native constructor keys/SID"
                );
                private.session = Some(session);
                plain
            }
        });
        hooks::after_native_trial(c, self.trial_number())?;
        let payload = verified.verify_inner(&plain)?;
        let reaction = (meta.kind == reactions::DIRECT_KIND)
            .then(|| reactions::Body::parse(payload.value())).transpose()?;
        let body = if let Some(reaction) = reaction {
            db::HistoryBody::Reaction(db::HistoryReaction::from_intent(&reaction.intent)?)
        } else if meta.kind == FILE_KIND {
            let file = FileEvent1::parse_payload(payload.value(), s.head.context)?;
            check_file_scope(s, &file, meta.role)?;
            self.verify_file_event(s, &file)?;
            db::HistoryBody::File(db::HistoryAttachment::from_event(&file)?)
        } else if meta.kind == revisions::DIRECT_KIND {
            db::HistoryBody::Revision(db::HistoryRevision::from_bytes(payload.value().fields(1)?[0].bytes()?.to_vec())?)
        } else if meta.kind == replies::DIRECT_REVISION_KIND {
            db::HistoryBody::ReplyRevision(db::HistoryRevision::from_bytes(payload.value().fields(1)?[0].bytes()?.to_vec())?)
        } else if meta.kind == replies::DIRECT_KIND {
            db::HistoryBody::Reply(db::HistoryReply::from_reply(&replies::Text::parse(payload.value())?)?)
        } else if meta.kind == 3 {
            db::HistoryBody::Text(payload.value().fields(1)?[0].text()?.to_owned())
        } else {
            let p = payload.value().fields(4)?;
            let offer = wire::ParsedControl2::parse(&chosen.offer)?;
            let grant = wire::ParsedControl2::parse(&chosen.grant)?;
            ensure!(
                p[0].fixed::<32>()? == offer.id() && p[1].fixed::<32>()? == grant.id(),
                "genesis selection payload"
            );
            if meta.kind == 1 {
                ensure!(
                    p[2] == offer.body().fields(8)?[3]
                        && p[3]
                            == a(private
                                .session
                                .as_ref()
                                .context("session")?
                                .keys()
                                .iter()
                                .map(b)),
                    "Init transcript/keys"
                );
            } else {
                ensure!(
                    p[2].text()? == selected.sid().context("SID")?
                        && p[3].fixed::<32>()? == private.guard()?.own().first.context("own A0")?,
                    "Confirm A0/SID"
                );
            }
            db::HistoryBody::Text(String::new())
        };
        private.guard_mut()?.apply(step, &meta, event.id(), seen)?;
        self.record_trial(event, seen)?;
        Ok(Some((body, reaction)))
    }
    pub fn queue(
        &mut self,
        c: u8,
        request: [u8; 16],
        text: String,
    ) -> Result<db::HistoryRequestOutcome> {
        self.queue_with_binding(c, request, text, None)
    }

    pub(super) fn queue_with_binding(
        &mut self,
        c: u8,
        request: [u8; 16],
        text: String,
        captured_peer: Option<Id>,
    ) -> Result<db::HistoryRequestOutcome> {
        let _timing = timing::span(timing::Metric::QueueOperation);
        ensure!(text.len() <= wire::MAX_TEXT, "Text cap");
        let (s, previous) = self.repository.text_queue_input(c, request)?.context("NeedHandshake")?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::phase("input");
        if let Some((outcome, old)) = previous {
            ensure!(old == text, "RequestIdConflict");
            return Ok(outcome);
        }
        ensure!(self.enabled.contains(&c), "context is paused");
        ensure!(s.head.phase == 3, "NeedHandshake");
        if let Some(peer) = captured_peer {
            ensure!(
                s.profile.peer.as_ref().is_some_and(|current| current.certificate == peer),
                "ScopedCapturedPeerChanged"
            );
        }
        // An idle live lane can admit and materialize one fresh text
        // together. If scheduling is unavailable, retain durable enqueue.
        // Never fall back after starting a trial or an ambiguous write.
        if db::scoped_context_index(c).is_some()
            && s.head.active && s.head.blocked.is_none()
            && !s.scoped_advance_pending
            && self.leases[context_index(c)].is_some()
            && self.repository.counts(c)?.queued == 0
            && self.repository.counts(c)?.debt == 0
            && let Ok(_permit) = self.window.reserve(c, 1)
            && self.live_lease(c, &s).is_ok()
        {
            let current = self.current(&s, now()?)?;
            let (report, event) = self.send_batch(c, &s, &current,
                std::iter::once((request, db::HistoryBody::Text(text))), true)?;
            let sequence = report.queued_sequence(c, request).context("committed live request")?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            db::direct_probe::phase("returned");
            return Ok(db::HistoryRequestOutcome { queue_sequence: sequence, event: Some(event) });
        }
        // Local commit checks this exact snapshot before staging and checks
        // current policy/time again at the final write gate.
        let report = self.commit(
            &s,
            db::RuntimeOperation::Queue {
                context: c,
                fence: s.fence(now()?),
                request,
                text,
            },
            Purpose2::Local,
            (0, 0),
        )?;
        if db::scoped_context_index(c).is_some() {
            self.scoped_text_turn = Some(ScopedTextTurn::Send(c));
        }
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::phase("returned");
        if let Some(queue_sequence) = report.queued_sequence(c, request) {
            return Ok(db::HistoryRequestOutcome { queue_sequence, event: None });
        }
        // A duplicate commit has no new queue entry. Read its exact outcome.
        Ok(self
            .repository
            .request(c, request)?
            .context("accepted request")?
            .0)
    }
    pub(super) fn materialize(&mut self, c: u8) -> Result<bool> {
        let _timing = timing::span(timing::Metric::MaterializeTurn);
        ensure!(context_index(c) < MAX_CONTEXTS, "context slot");
        // Root counters are authenticated, generation-coherent and checked for
        // poison. An empty turn has no trial/dispatch needing policy authority.
        if self.repository.counts(c)?.queued == 0 && !self.queue_next_direct_reaction(c)? {
            return Ok(false);
        }
        let _active_timing = timing::span(timing::Metric::MaterializeActive);
        let (s, current) = self.require(c, false)?;
        if !s.head.active || s.head.blocked.is_some() {
            return Ok(false);
        }
        let count = self.repository.counts(c)?.queued.min(4) as usize;
        if count == 0 {
            return Ok(false);
        }
        let mut items = self.repository.queue(c, 0, count)?;
        ensure!(items.len() == count, "queue batch cardinality");
        if let Some(position) = items.iter().position(|item| matches!(item.body,
            db::HistoryBody::Revision(_) | db::HistoryBody::ReplyRevision(_) | db::HistoryBody::Reply(_) | db::HistoryBody::Reaction(_))) {
            if position == 0 {
                let item = &items[0];
                match &item.body {
                    db::HistoryBody::Reaction(body) => {
                        if !self.matches_current_direct_reaction(c, &s, body.intent()?)? {
                            self.commit(&s, db::RuntimeOperation::RetireReaction {
                                context: c, fence: s.fence(now()?), request: item.request, sequence: item.sequence,
                            }, Purpose2::Local, (0, 0))?;
                            return Ok(true);
                        }
                        self.current_reaction_support(&s, &current)?;
                    }
                    db::HistoryBody::Reply(reply) => {
                        if self.repository.direct_reply_target(c, reply.reply()?.target, true)?.is_none() {
                            self.commit(&s, db::RuntimeOperation::RetireReply {
                                context: c, fence: s.fence(now()?), request: item.request, sequence: item.sequence,
                            }, Purpose2::Local, (0, 0))?;
                            return Ok(true);
                        }
                        self.current_reply_support(&s, &current)?;
                    }
                    db::HistoryBody::Revision(body) | db::HistoryBody::ReplyRevision(body) => {
                        let revision = body.revision()?;
                        let chain = self.repository.revision_chain(db::revisions::Location::Contact(c), revision.original.event)?
                            .unwrap_or(db::revisions::Chain::new(revision.original, None)?);
                        let active_scope = s.head.dialog.zip(s.head.epoch).map(|(dialog, epoch)|
                            revisions::Scope::Direct { context:s.head.context, dialog, epoch });
                        if active_scope != Some(revision.original.scope) || !chain.may_extend(&revision, None) {
                            self.commit(&s, db::RuntimeOperation::RetireRevision {
                                context: c, fence: s.fence(now()?), request: item.request, sequence: item.sequence,
                            }, Purpose2::Local, (0, 0))?;
                            return Ok(true);
                        }
                        self.current_revision_support(&s, &current)?;
                        if matches!(item.body, db::HistoryBody::ReplyRevision(_)) {
                            self.current_reply_support(&s, &current)?;
                        }
                    }
                    _ => unreachable!("typed materialization selection"),
                }
                items.truncate(1);
            } else {
                items.truncate(position);
            }
        }
        let Ok(_permit) = self.window.reserve_or_wake(c, items.len()) else {
            return Ok(false);
        };
        self.send_batch(c, &s, &current, items.into_iter().map(|item| (item.request, item.body)), false)?;
        Ok(true)
    }

    fn send_batch(
        &mut self,
        c: u8,
        s: &db::RuntimeSnapshot,
        current: &policy::Current2,
        items: impl ExactSizeIterator<Item = ([u8; 16], db::HistoryBody)>,
        inline: bool,
    ) -> Result<(db::CommitReport, Id)> {
        let count = items.len();
        ensure!((1..=4).contains(&count) && (!inline || count == 1), "send batch size");
        if db::scoped_context_index(c).is_some() {
            s.profile.next_author_sequence.checked_add(count as u64)
                .context("scoped author sequence exhausted")?;
        }
        let selected = self.selected(s)?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("selected");
        let mut trial = self.native(c, s)?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("forked");
        ensure!(self.trial_view.is_none(), "nested native batch");
        self.trial_view = Some(TrialView2::new(c));
        self.stats.ram_refs[context_index(c)] = count;
        self.stats.max_ram_refs[context_index(c)] =
            self.stats.max_ram_refs[context_index(c)].max(count);
        let result = (|| -> Result<(db::CommitReport, Id)> {
            let mut rows = Vec::with_capacity(count);
            let mut ids = Vec::with_capacity(count);
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            db::direct_probe::mark("sender_trial");
            for (offset, (request, body)) in items.enumerate() {
                let (event, row) = self.trial_send(
                    c,
                    s,
                    &mut trial,
                    &selected,
                    &s.selection,
                    SendInput2 {
                        credential: &current.peers[usize::from(s.head.role)],
                        sequence: s
                            .profile
                            .next_author_sequence
                            .checked_add(offset as u64)
                            .context("author sequence")?,
                        request,
                        body,
                    },
                )?;
                ids.push(event.id());
                rows.push(row);
            }
            let mut target = s.head.clone();
            target.native_generation = target
                .native_generation
                .checked_add(1)
                .context("native generation")?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            db::direct_probe::mark("seal_begin");
            let after = trial.seal(&s.profile, &target, self.context_encryption(c)?)?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            db::direct_probe::mark("sealed");
            self.stats.max_native_bytes = self.stats.max_native_bytes.max(after.len());
            let hash = wire::hash(b"", &after);
            let first = ids[0];
            let native = db::HistoryNativeTransition {
                before_hash: s.head.native_hash,
                after_blob: after,
                frame_ids: ids,
            };
            let fence = s.fence(now()?);
            let operation = if inline {
                db::RuntimeOperation::SendText { context: c, fence, rows, native }
            } else {
                db::RuntimeOperation::Materialize { context: c, fence, rows, native }
            };
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            db::direct_probe::mark("sender_commit");
            let report = self.commit(s, operation, Purpose2::Local, (count as u64, 0))?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            db::direct_probe::mark("sender_saved");
            self.cache_native(c, hash, trial)?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            db::direct_probe::mark("recached");
            // All durable originals and control events need a turn on either role.
            // Only materialization advances the outbound counter. Receipt wakes
            // on the same watch must not erase a concurrent outbound hint.
            self.direct_text_ready[context_index(c)].send_modify(|n| *n = n.wrapping_add(1));
            self.stats.materialized += count as u64;
            Ok((report, first))
        })();
        self.trial_view = None;
        self.stats.ram_refs[context_index(c)] = 0;
        result
    }
    pub(super) fn credential(
        &mut self,
        c: u8,
        id: Id,
        supplied: &BTreeMap<Id, Vec<u8>>,
        current: &policy::Current2,
    ) -> Result<wire::RootVerifiedCredential> {
        let _timing = timing::span(timing::Metric::Credential);
        if let Some((_, credential)) = self.credential_cache.iter().find(|(old, _)| *old == id) {
            ensure!(
                supplied
                    .get(&id)
                    .is_none_or(|raw| raw.as_slice() == credential.raw()),
                "authority exact bytes"
            );
            return Ok(credential.clone());
        }
        let raw = if let Some(raw) = supplied.get(&id) {
            raw.clone()
        } else {
            self.repository.authority(c, id)?
        };
        // Preserve the supplied/catalogue lookup and exact reference checks.
        // A historical credential can differ even with the same certificate.
        let credential = if let Some(peer) = current.peers.iter().find(|peer| {
            peer.raw() == raw.as_slice() && peer.reference() == id
        }) {
            peer.clone()
        } else {
            let parsed = wire::ParsedCredentialBundle::parse(&raw)?;
            ensure!(parsed.reference() == id, "authority hash");
            parsed.verify_root()?
        };
        if self.credential_cache.len() == 8 {
            self.credential_cache.pop_front();
        }
        self.credential_cache.push_back((id, credential.clone()));
        Ok(credential)
    }
    pub(super) fn ingest(
        &mut self,
        c: u8,
        raw: Vec<u8>,
        supplied: &BTreeMap<Id, Vec<u8>>,
        head: bool,
        grant: Option<Id>,
    ) -> Result<Id> {
        self.accept_event(c, raw, supplied, head, grant, false).map(|(id, _)| id)
    }

    pub(super) fn ingest_live_text(
        &mut self,
        c: u8,
        raw: Vec<u8>,
        supplied: &BTreeMap<Id, Vec<u8>>,
    ) -> Result<Id> {
        let (id, committed) = self.accept_event(c, raw, supplied, false, None, true)?;
        if committed.is_some() {
            self.direct_text_ready[context_index(c)].send_modify(|_| {});
        }
        Ok(id)
    }

    /// Only a new readable commit in this turn can answer Deliver directly.
    /// Pending rows and retransmissions still use Complete and normal repair.
    pub(super) fn ingest_push(
        &mut self,
        c: u8,
        raw: Vec<u8>,
        supplied: &BTreeMap<Id, Vec<u8>>,
    ) -> Result<(Id, Option<(Value, network::AckProgress2)>)> {
        let (id, committed) = self.accept_event(c, raw, supplied, false, None, true)?;
        if let Some(receipt) = committed {
            ensure!(receipt.fields().event == id, "push receipt event");
            if let Some(reply) = self.pushed_receipt(c, receipt)? {
                return Ok((id, Some(reply)));
            }
            // Older receipts precede this one. Let the usual ACK page cover
            // the prefix without racing the reply on a second stream.
            self.direct_text_ready[context_index(c)].send_modify(|_| {});
        }
        Ok((id, None))
    }

    fn accept_event(
        &mut self,
        c: u8,
        raw: Vec<u8>,
        supplied: &BTreeMap<Id, Vec<u8>>,
        head: bool,
        grant: Option<Id>,
        single_live: bool,
    ) -> Result<(Id, Option<wire::ParsedReceipt2>)> {
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("take");
        let _timing = timing::span(timing::Metric::IngestOperation);
        let (s, current) = self.require(c, true)?;
        ensure!(
            s.head.active && s.head.blocked.is_none(),
            "NeedHandshake/Blocked"
        );
        let selected = self.selected(&s)?;
        let event = wire::ParsedEvent2::parse(&raw)?;
        if event.core().kind == reactions::DIRECT_KIND {
            ensure!(event.raw().len() <= reactions::MAX_PACKET
                && self.leases[context_index(c)].as_ref().is_some_and(|lease| {
                    super::group_transfer::supports_reactions(&lease.connection)
                }), "Reaction requires its negotiated ALPN and event bound");
            self.current_reaction_support(&s, &current)?;
        }
        if replies::is_revision_kind(event.core().kind) {
            ensure!(self.leases[context_index(c)].as_ref().is_some_and(|lease| {
                super::group_transfer::supports_revisions(&lease.connection)
            }), "Revision requires its negotiated ALPN");
            self.current_revision_support(&s, &current)?;
        }
        if matches!(event.core().kind, replies::DIRECT_KIND | replies::DIRECT_REVISION_KIND) {
            ensure!(self.leases[context_index(c)].as_ref().is_some_and(|lease| {
                super::group_transfer::supports_replies(&lease.connection)
            }), "Reply requires its negotiated ALPN");
            self.current_reply_support(&s, &current)?;
        }
        ensure!(
            event.core().role == 1 - s.head.role && wire::is_user_event(event.core().kind) && event.core().n > 0,
            "peer Text role"
        );
        let old = if let Some(old) = self
            .repository
            .source(c, event.core().role, event.core().n)?
        {
            Some(old.raw)
        } else {
            self.repository.pending(c, event.core().n)?.map(|p| p.body)
        };
        if old.as_ref() == Some(&raw) {
            return Ok((event.id(), None));
        }
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("source_credential");
        let original = self.credential(c, event.core().author_auth, supplied, &current)?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("event_signature");
        let verified = event.clone().verify_using(&selected, &original, Some(self.repository.event_signatures()))?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("event_checked");
        if let Some(old) = old {
            self.block(
                c,
                &s,
                "signed source fork",
                vec![old, raw, original.raw().to_vec()],
            )?;
            anyhow::bail!("signed source fork");
        }
        if event.core().kind == FILE_KIND {
            self.current_file_feature(&s, &current)?;
            let frontier = self.repository.frontiers(c)?.next[usize::from(event.core().role)];
            ensure!(event.core().n == frontier, "File descriptor must reach the native frontier first");
            let mut private = self.native(c, &s)?;
            ensure!(matches!(self.trial_receive(c, &s, &mut private, &selected, &s.selection, &verified)?.0, db::HistoryBody::File(_)),
                "Invalid attachment payload");
        }
        let peer = &current.peers[usize::from(1 - s.head.role)];
        // This path is only for a single ordinary live text. Do not combine
        // repair, a backlog, a changed signing grant, or a suspended drain.
        if single_live
            && event.core().kind == 3
            && db::scoped_context_index(c).is_some()
            && original.reference() == peer.reference()
            && self.repository.pending_status(c)? == (0, false)
        {
            let schedule = hooks::load()?;
            if !(schedule.applies(c) && schedule.suspend_drain)
                && let Some(receipt) = self.receive_rows(
                    c,
                    &s,
                    &current,
                    &selected,
                    Incoming2::Live(verified, original.clone()),
                )?
            {
                return Ok((event.id(), Some(receipt)));
            }
        }
        self.commit(
            &s,
            db::RuntimeOperation::AcceptPending {
                context: c,
                fence: s.fence(now()?),
                source: raw,
                head,
                grant,
                admission_author_ref: peer.reference(),
                auth: auth(&[&original, peer]),
            },
            Purpose2::Peer,
            (0, 0),
        )?;
        if matches!(event.core().kind, 3 | replies::DIRECT_KIND | replies::DIRECT_REVISION_KIND)
            && db::scoped_context_index(c).is_some()
        {
            self.scoped_text_turn = Some(ScopedTextTurn::Receive(c));
        }
        let pending = self.repository.repair_state(c)?;
        self.stats.max_pending[context_index(c)] =
            self.stats.max_pending[context_index(c)].max(pending.pending);
        if head {
            self.stats.head_repairs[context_index(c)] += 1;
            eprintln!(
                "od2_funded_head context={c} ordinary_pending={} ordinal={} id={}",
                pending.pending,
                event.core().n,
                hex(&event.id())
            );
        }
        Ok((event.id(), None))
    }
    pub(super) fn drain(&mut self, c: u8) -> Result<bool> {
        let _timing = timing::span(timing::Metric::DrainTurn);
        ensure!(context_index(c) < MAX_CONTEXTS, "context slot");
        let (pending, head) = self.repository.pending_status(c)?;
        if pending == 0 && !head {
            return Ok(false);
        }
        let _active_timing = timing::span(timing::Metric::DrainActive);
        let (s, current) = self.require(c, true)?;
        let schedule = hooks::load()?;
        if !s.head.active
            || s.head.blocked.is_some()
            || (schedule.applies(c) && schedule.suspend_drain)
        {
            return Ok(false);
        }
        let Some((first, pending)) = self.repository.next_pending(c)? else {
            return Ok(false);
        };
        let selected = self.selected(&s)?;
        Ok(self.receive_rows(c, &s, &current, &selected, Incoming2::Pending(first, pending))?.is_some())
    }

    fn receive_rows(
        &mut self,
        c: u8,
        s: &db::RuntimeSnapshot,
        current: &policy::Current2,
        selected: &wire::StaticSelection2,
        incoming: Incoming2,
    ) -> Result<Option<wire::ParsedReceipt2>> {
        let (first, live) = match &incoming {
            Incoming2::Pending(n, _) => (*n, false),
            Incoming2::Live(event, _) => (event.event().core().n, true),
        };
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if live {
            db::direct_probe::mark("receiver_trial");
        }
        let mut first_item = Some(incoming);
        let mut private = self.native(c, s)?;
        if live && private.guard()?.peer().next != first {
            return Ok(None);
        }
        ensure!(
            private.guard()?.peer().next == first,
            "Native/readable frontier mismatch"
        );
        ensure!(self.trial_view.is_none(), "nested native batch");
        self.trial_view = Some(TrialView2::new(c));
        let result = (|| -> Result<Option<wire::ParsedReceipt2>> {
            let own = &current.peers[usize::from(s.head.role)];
            let peer = &current.peers[usize::from(1 - s.head.role)];
            let mut rows = Vec::with_capacity(4);
            let mut events = Vec::with_capacity(4);
            let mut last_receipt = None;
            let limit = if live { 1 } else { 4 };
            for offset in 0..limit {
                let n = first.checked_add(offset).context("pending ordinal")?;
                let item = if let Some(item) = first_item.take() {
                    item
                } else if let Some(row) = self.repository.pending(c, n)? {
                    Incoming2::Pending(n, row)
                } else {
                    break;
                };
                let (verified, original) = match item {
                    Incoming2::Live(event, credential) => (event, credential),
                    Incoming2::Pending(_, row) => {
                        let event = wire::ParsedEvent2::parse(&row.body)?;
                        let credential = self.credential(
                            c,
                            event.core().author_auth,
                            &BTreeMap::new(),
                            current,
                        )?;
                        (event.verify_using(selected, &credential, Some(self.repository.event_signatures()))?, credential)
                    }
                };
                let event = verified.event();
                let (body, reaction) = match self.receive_if_ready(
                    c,
                    s,
                    &mut private,
                    selected,
                    &s.selection,
                    &verified,
                ) {
                    Ok(Some(body)) => body,
                    Ok(None) => break,
                    Err(error) => {
                        if error.downcast_ref::<db::Error>().is_none()
                            && !matches!(
                                error.downcast_ref::<kilogram_ratchet::ordered::NativeFailure>(),
                                Some(kilogram_ratchet::ordered::NativeFailure::Operational(_))
                            )
                        {
                            self.block(
                                c,
                                s,
                                "invalid signed pending",
                                vec![event.raw().to_vec(), original.raw().to_vec()],
                            )?;
                        }
                        return Err(error);
                    }
                };
                #[cfg(all(test, feature = "verification-scoped-fixture"))]
                db::direct_probe::mark("receipt_start");
                ensure!(s.head.context == selected.c() && event.core().n == n,
                    "receipt runtime scope/ordinal");
                let receipt = wire::ParsedReceipt2::sign_for_event(
                    &verified,
                    selected,
                    own,
                    self.context_device(c)?,
                )?;
                #[cfg(all(test, feature = "verification-scoped-fixture"))]
                db::direct_probe::mark("receipt_checked");
                let (text, attachment, revision, reply) = match body {
                    db::HistoryBody::Reaction(_) => (String::new(), None, None, None),
                    db::HistoryBody::Text(text) => (text, None, None, None),
                    db::HistoryBody::File(file) => (String::new(), Some(file), None, None),
                    db::HistoryBody::Revision(revision)
                    | db::HistoryBody::ReplyRevision(revision) => {
                        (String::new(), None, Some(revision), None)
                    }
                    db::HistoryBody::Reply(reply) => (String::new(), None, None, Some(reply)),
                };
                rows.push(db::HistoryReadable2 {
                    source: event.raw().to_vec(),
                    text,
                    auth: auth(&[own, peer]),
                    readable_author_ref: peer.reference(),
                    receiver_receipt: Some(receipt.raw().to_vec()),
                    attachment,
                    revision,
                    reply,
                    reaction,
                });
                events.push((event.clone(), private.guard()?.clone()));
                last_receipt = Some(receipt);
            }
            if rows.is_empty() {
                return Ok(None);
            }
            let count = rows.len();
            let mut target = s.head.clone();
            target.native_generation = target
                .native_generation
                .checked_add(1)
                .context("native generation")?;
            let after = private.seal(&s.profile, &target, self.context_encryption(c)?)?;
            self.stats.max_native_bytes = self.stats.max_native_bytes.max(after.len());
            let hash = wire::hash(b"", &after);
            let native = db::HistoryNativeTransition {
                before_hash: s.head.native_hash,
                after_blob: after,
                frame_ids: events.iter().map(|(event, _)| event.id()).collect(),
            };
            let fence = s.fence(now()?);
            let operation = if live {
                db::RuntimeOperation::ReceiveText {
                    context: c,
                    fence,
                    rows,
                    native,
                }
            } else {
                db::RuntimeOperation::Drain {
                    context: c,
                    fence,
                    rows,
                    native,
                }
            };
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            if live {
                db::direct_probe::mark("receiver_commit");
            }
            self.commit(s, operation, Purpose2::Peer, (0, count as u64))?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            if live {
                db::direct_probe::mark("receiver_saved");
            }
            self.cache_native(c, hash, private)?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            {
                db::direct_probe::mark("readable");
                db::direct_probe::readable();
            }
            // The live caller chooses a correlated reply or the normal wake.
            if !live {
                self.direct_text_ready[context_index(c)].send_modify(|_| {});
            }
            for (event, guard) in events {
                let line = format!(
                    "od2_readable_commit context={c} role={} n={} g={} index={} id={} own_g={} own_index={} own_first={} rotate_due={}\n",
                    event.core().role,
                    event.core().n,
                    event.meta().expected.g,
                    event.meta().index,
                    hex(&event.id()),
                    guard.own().g,
                    guard.own().index,
                    guard.own().first.map(|id| hex(&id)).unwrap_or_default(),
                    guard.rotate_due()
                );
                eprint!("{line}");
            }
            self.stats.readable += count as u64;
            Ok(last_receipt)
        })();
        self.trial_view = None;
        result
    }
    fn block(
        &mut self,
        c: u8,
        s: &db::RuntimeSnapshot,
        reason: &str,
        evidence: Vec<Vec<u8>>,
    ) -> Result<()> {
        self.commit(
            s,
            db::RuntimeOperation::Block {
                context: c,
                fence: s.fence(now()?),
                reason: reason.into(),
                evidence,
            },
            Purpose2::Peer,
            (0, 0),
        )?;
        if let Some(lease) = self.leases[context_index(c)].take() {
            lease.invalidate();
        }
        Ok(())
    }
    pub(super) fn acknowledge(
        &mut self,
        c: u8,
        raw: Vec<u8>,
        supplied: &BTreeMap<Id, Vec<u8>>,
    ) -> Result<()> {
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("ack_owner");
        let _timing = timing::span(timing::Metric::AcknowledgeOperation);
        let (s, current) = self.require(c, true)?;
        let selected = self.selected(&s)?;
        let receipt = wire::ParsedReceipt2::parse(&raw)?;
        let r = receipt.fields();
        ensure!(r.lane == s.head.role, "receipt own lane");
        let (source, previous) = self.repository.acknowledge_input(c, r.lane, r.n)?;
        if previous.as_ref() == Some(&raw) {
            return Ok(());
        }
        let event = wire::ParsedEvent2::parse(&source)?;
        let author = self.credential(c, event.core().author_auth, &BTreeMap::new(), &current)?;
        let verified = event.verify_using(&selected, &author, Some(self.repository.event_signatures()))?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("ack_source");
        let receiver = self.credential(c, r.receiver_auth, supplied, &current)?;
        receipt.verify(&verified, &selected, &receiver)?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("ack_receipt");
        self.commit(
            &s,
            db::RuntimeOperation::Acknowledge {
                context: c,
                fence: s.fence(now()?),
                raw,
                auth: auth(&[&receiver]),
            },
            Purpose2::Peer,
            (0, 0),
        )?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("ack_saved");
        Ok(())
    }
}

fn check_file_scope(s: &db::RuntimeSnapshot, file: &FileEvent1, role: u8) -> Result<()> {
    let sender = usize::from(role);
    let recipient = usize::from(1 - role);
    let credential = |index: usize| -> Result<_> {
        Ok(wire::ParsedCredentialBundle::parse(&s.spec.credentials[index])?.verify_root()?)
    };
    let author = credential(sender)?;
    let peer = credential(recipient)?;
    let expected = FileScope {
        context: s.head.context,
        sender_account: s.spec.accounts[sender],
        sender_device: *author.certificate().device_id().as_bytes(),
        recipient_account: s.spec.accounts[recipient],
        recipient_device: *peer.certificate().device_id().as_bytes(),
    };
    ensure!(file.descriptor.scope == expected, "File descriptor author or recipient scope");
    Ok(())
}
