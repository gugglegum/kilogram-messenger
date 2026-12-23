use super::*;
use serde_json::{Value, json};

pub(super) fn identity(peer: Peer) -> Value {
    json!({"account":hex(&peer.account), "device":hex(&peer.device), "certificate":hex(&peer.certificate)})
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn group_view(&mut self) -> Result<Value> {
        if self
            .repository
            .groups_layout()
            .ok()
            .and_then(|layout| layout.upgrade)
            .is_none()
        {
            return Ok(json!({"supported":false,"groups":[]}));
        }
        let account = self.repository.account_profile()?;
        let device = *self.device.device_id().as_bytes();
        let directory = &account.directory;
        let clock_floor = self.group_clock_floor(account.wall_high_water);
        let deadline_wall = now().ok().filter(|wall| *wall >= clock_floor);
        if let Some(wall) = deadline_wall {
            if let Err(error) = self.reconcile_reaction_projection(wall) {
                if self.diagnostics.enabled() {
                    eprintln!("reaction_maintenance_unavailable {error}");
                }
            }
        }
        let mut cards = Vec::new();
        let mut repaired_revision_dependencies = false;
        let copies = self.repository.group_file_copies()?;
        let reserved = if copies.iter().any(|copy| copy.state.event().is_none()) {
            self.forward_reserved_object()?
        } else {
            None
        };
        for mut record in self.repository.group_records()? {
            if let Some(wall) = deadline_wall
                && let Some(updated) = self.reconcile_group_deadlines(&record, wall)?
            {
                record = updated;
            }
            if deadline_wall.is_some() {
                self.reconcile_room_reactions(&record)?;
            }
            let location = db::revisions::Location::Group(record.id());
            let (mut waiting_revisions, mut unavailable_revisions) = self.repository.revision_counts(location)?;
            if !repaired_revision_dependencies && waiting_revisions > 0
                && !matches!(record.phase, Phase::Retiring | Phase::Conflict)
                && self.repository.group_revision_repair_ready(record.id())?
            {
                let id = record.id();
                self.save_group(Change::edit(record)?)?;
                record = self.repository.group_record(id)?.context("Missing group after revision repair")?;
                (waiting_revisions, unavailable_revisions) = self.repository.revision_counts(location)?;
                repaired_revision_dependencies = true;
            }
            let channel = record.kind()? == Kind::Channel;
            let scoped_mode = record.current_scoped()?;
            let scoped = self.scoped_room_for(&record)?;
            let own = |peer: Peer| scoped.as_ref().map_or(
                peer.account == account.account && peer.device == device,
                |identity| peer == identity.local().data.peer,
            );
            let channel_state = if channel { Some(self.channel_state(&record)?) } else { None };
            let windows = if channel { self.repository.channel_windows(record.id())? } else { Default::default() };
            let channel_audience = channel_state.as_ref()
                .map(|state| channel::Audience::new(state.membership, &record.roster)).transpose()?;
            let mut invitation = record.pending.as_ref().map(|pending| json!({
                "id":hex(&pending.offer.data.id),
                "target":identity(pending.offer.data.target),
                "audience":pending.offer.data.audience.iter().map(|peer|identity(*peer)).collect::<Vec<_>>(),
                "ready":pending.ready.len(),
                "expires":pending.offer.data.expires
            }));
            let mut candidate = None;
            if let Some(incoming) = self.scoped_incoming(&record)?.filter(|incoming| !incoming.declined) {
                invitation = Some(json!({
                    "id":hex(&incoming.offer.header().id),
                    "target":identity(incoming.offer.header().creator),
                    "audience":incoming.offer.roster()?.iter().map(|leaf|identity(leaf.data.peer)).collect::<Vec<_>>(),
                    "ready":0,"expires":incoming.offer.header().expires,
                }));
            } else if let Some(pending) = scoped.as_ref().and_then(|state| state.pending())
                && matches!(pending.staged, super::super::scoped_rooms::Control::Offer(_)
                    | super::super::scoped_rooms::Control::AnchoredOffer(_))
                && deadline_wall.is_some_and(|wall| wall < pending.offer.header().expires)
            {
                invitation = Some(json!({
                    "id":hex(&pending.offer.header().id),
                    "target":pending.candidate.as_ref().map_or_else(||identity(pending.offer.header().creator),
                        |entry|identity(entry.data.proof.leaf().data.peer)),
                    "audience":pending.offer.roster()?.iter().map(|leaf|identity(leaf.data.peer)).collect::<Vec<_>>(),
                    "ready":usize::from(pending.candidate.is_some()),"expires":pending.offer.header().expires,
                }));
                candidate = pending.candidate.as_ref().map(|entry|hex(&entry.data.offer));
            }
            let binding = scoped.as_ref().and_then(|state| state.pending_bind()
                .filter(|pending| deadline_wall.is_some_and(|wall| wall < pending.expires))
                .and_then(|pending| {
                    use super::super::scoped_rooms::BindPhase;
                    let pending = match pending.phase { BindPhase::Received => pending, _ => return None };
                    let peer = state.proof(pending.member).ok()?.leaf().data.peer;
                    Some(json!({"request":hex(&pending.offer.data.request),
                        "relationship":hex(&pending.contact.relationship), "member":identity(peer)}))
                }));
            let members = record
                .roster
                .iter()
                .map(|member| {
                    let route = if own(member.data.peer) {
                        "Local"
                    } else if channel && !own(record.creator())
                        && member.data.peer != record.creator()
                    {
                        "ChannelRoster"
                    } else if windows.iter().any(|window| window.reader_leaf == member.data.id)
                        || (!channel && record.phase == Phase::Active
                            && self.group_chain_unavailable.contains(&(record.id(), member.data.id)))
                    {
                        "ChainUnavailable"
                    } else if scoped.is_some() {
                        if let Some((reference, deadline)) = scoped.as_ref().and_then(|identity| identity.carrier(member.data.peer.device)) {
                            let context = self.repository.resolve_context(reference).ok().map(|value| value.ordinal());
                            if deadline_wall.is_some_and(|wall| wall < deadline) && context.and_then(|c| self.leases[context_index(c)].as_ref())
                                .is_some_and(|lease| lease.valid.load(std::sync::atomic::Ordering::Acquire) && std::time::Instant::now() < lease.deadline) {
                                "Ready"
                            } else { "Waiting" }
                        } else { "MissingContact" }
                    } else if let Some((index, _)) = directory
                        .relationships
                        .iter()
                        .enumerate()
                        .find(|(_, relation)| {
                            relation
                                .peer
                                .as_ref()
                                .is_some_and(|peer| peer.account == member.data.peer.account)
                        })
                    {
                        match self.leases[index * 2].as_ref().filter(|lease| {
                            lease.valid.load(std::sync::atomic::Ordering::Acquire)
                                && std::time::Instant::now() < lease.deadline
                        }) {
                            Some(lease) if channel && super::super::group_transfer::supports_channels(&lease.connection) => "Ready",
                            Some(lease) if !channel && super::super::group_transfer::supports_groups(&lease.connection) => "Ready",
                            Some(_) => "Unsupported",
                            None => "Waiting",
                        }
                    } else {
                        "MissingContact"
                    };
                    json!({"id":hex(&member.data.id),"peer":identity(member.data.peer),
                    "local":own(member.data.peer),"route":route})
                })
                .collect::<Vec<_>>();
            let files_ready = self.group_file_scope(record.id(), record.head).is_ok();
            let mut imports = Vec::new();
            for copy in copies.iter().filter(|copy| copy.scope.group == record.id()
                && copy.state.event().is_none() && Some(copy.object) != reserved)
            {
                use db::group_attachments::State;
                let info = self.repository.group_file_draft(copy.object)?.map(|file| file.descriptor()).transpose()?;
                let original = self.repository.group_file_intent(copy.object)?;
                let status = match copy.state {
                    State::Ready if channel_audience.map_or(copy.scope.origin == record.head, |audience| {
                        copy.scope.is_channel() && copy.scope.origin.id == audience.revision
                    }) => "ready",
                    State::Ready => "stale",
                    State::Importing if self.file_outcome(copy.object) == Some("preparing") => "preparing",
                    State::Importing => "interrupted",
                    State::Retiring { cleanup_failed: true, .. } => "cleanup",
                    _ => "retiring",
                };
                imports.push(json!({"object":hex(&copy.object),"revision":copy.revision,
                    "name":info.as_ref().map(|descriptor| descriptor.metadata.name()),"size":copy.size,
                    "status":status,"origin":copy.scope.origin,"original":original.map(|intent| hex(&intent.request))}));
            }
            let exports = self.repository.group_exports(record.id())?.into_iter()
                .map(|export| self.export_review_view(export)).collect::<Vec<_>>();
            cards.push(json!({
                "id":hex(&record.id()),"title":record.title().to_owned(),"head":record.head,
                "phase":record.phase,"revision":record.revision,"creator":identity(record.creator()),
                "channel_audience":channel_audience,
                "channel_expired":channel_state.as_ref().map_or(0, |state| state.skipped),
                "recovery_gap":channel && (self.repository.room_reader_boundary(record.id())?.is_some_and(|value| value.cut.is_some())
                    || self.repository.resumed_reader_boundary(record.id())?.is_some()),
                "channel_window_exhausted":record.phase == Phase::Active
                    && record.local.as_ref().is_some_and(|leaf| windows.iter().any(|window|
                        window.reader_leaf == leaf.data.id && window.requested == record.head)),
                "is_creator":own(record.creator()),"members":members,"invitation":invitation,
                "scoped":scoped_mode,"scoped_candidate":candidate,
                "scoped_binding":binding,
                "waiting":record.gaps.len(), "waiting_revisions":waiting_revisions, "unavailable_revisions":unavailable_revisions,
                "can_archive":record.can_archive() && self.repository.can_archive_group_files(record.id())?,
                "files_ready":files_ready,"imports":imports,"exports":exports,
                "file_import_notice":self.group_import_notice(record.id()),
            }));
        }
        Ok(json!({"supported":true,"channels":self.repository.channels_layout()?.upgrade.is_some(),
            "scoped":self.repository.scoped_identity_layout()?.upgrade.is_some(),
            "groups":cards,"resources":self.resources.snapshot()}))
    }

    pub(in crate::ordered_dialog::runtime2) fn group_page(
        &self,
        id: Id,
        before: Option<Id>,
    ) -> Result<Value> {
        let record = self
            .repository
            .group_record(id)?
            .context("Группа недоступна")?;
        ensure!(record.phase != Phase::Retiring, "Идёт удаление архива");
        let end = match before {
            Some(cursor) => record
                .events
                .iter()
                .position(|row| row.event == cursor)
                .context("Границы групповой истории изменились")?,
            None => record.events.len(),
        };
        let start = end.saturating_sub(6);
        self.group_window(record, start, end, false)
    }

    pub(in crate::ordered_dialog::runtime2) fn group_page_around(&self, id: Id, point: db::groups::Position) -> Result<Value> {
        let record = self.repository.group_record(id)?.context("Группа недоступна")?;
        let end = record.events.binary_search(&point).ok().context("Позиция группы недоступна")? + 1;
        let page = self.group_window(record, end.saturating_sub(6), end, false)?;
        ensure!(page["rows"].as_array().is_some_and(|rows| rows.iter().any(|row| row["id"] == hex(&point.event))),
            "Позиция группы недоступна");
        Ok(page)
    }

    pub(in crate::ordered_dialog::runtime2) fn group_page_after(&self, id: Id, point: db::groups::Position) -> Result<Value> {
        let record = self.repository.group_record(id)?.context("Группа недоступна")?;
        let start = record.events.binary_search(&point).ok().context("Позиция группы недоступна")? + 1;
        let end = (start + 6).min(record.events.len());
        self.group_window(record, start, end, true)
    }

    fn group_window(&self, record: Record, start: usize, end: usize, forward: bool) -> Result<Value> {
        ensure!(record.phase != Phase::Retiring, "Идёт удаление архива");
        let id = record.id();
        let visible = record
            .events
            .iter()
            .skip(start)
            .take(end - start)
            .map(|row| row.event)
            .collect::<Vec<_>>();
        let history = self.repository.group_history(id, &visible)?;
        let copies = self.repository.group_file_copies()?;
        let mut rows = Vec::new();
        let mut used = 0;
        let mut boundary = if forward { start } else { end };
        let mut rows_in_order = visible.iter().zip(history).enumerate().collect::<Vec<_>>();
        if !forward { rows_in_order.reverse(); }
        for (offset, (id, (row, origin))) in rows_in_order {
            let index = start + offset;
            let consumed = if forward { index + 1 } else { index };
            let header = row.event.header();
            if row.event.is_hidden() {
                boundary = consumed;
                continue;
            }
            let text = row.event.text().unwrap_or_default();
            let file = if matches!(&row.event, Application::File(_)) {
                Some(self.group_file_card(&record, *id, &copies)?)
            } else {
                None
            };
            let reply = matches!(row.event, Application::Reply(_));
            let (version, edit) = if row.event.text().is_some() {
                (self.group_version_projection(&record, *id, reply)?, self.group_version_target(&record, *id)?)
            } else {
                (Value::Null, Value::Null)
            };
            let mut json = json!({
                "id":hex(id),"head":header.head,"author":hex(&header.author),"origin":origin,
                "height":row.height,"waiting":row.waiting,"text":text,
                "reading_point":db::reading::Point::Room(record.events[index]),
                "request":hex(&header.request),"file":file,
                "version":version,"edit":edit,
                "delivery":row.deliveries.iter().map(|(peer,state)| {
                    let wire = record.debts.iter().find(|debt|debt.event == Some(*id) && debt.target == *peer);
                    json!({"peer":identity(*peer),"state":state,"wire":wire.map(|debt|hex(&debt.wire_id))})
                }).collect::<Vec<_>>()
            });
            if reply {
                json["reply"] = json!(version["retracted"] != true && version["conflict"] != true);
            }
            let mut bytes = serde_json::to_vec(&json)?.len() + 1;
            if rows.is_empty() && bytes > 40 * 1024 && (json["version"]["text"].is_string() || json["version"]["retracted"] == true) {
                json["text"] = json!("");
                bytes = serde_json::to_vec(&json)?.len() + 1;
            }
            used += bytes;
            if used > 40 * 1024 {
                ensure!(
                    !rows.is_empty(),
                    "Групповое сообщение выходит за пределы страницы"
                );
                break;
            }
            rows.push(json);
            boundary = consumed;
        }
        if !forward { rows.reverse(); }
        let first = if forward { start } else { boundary };
        let last = if forward { boundary } else { end };
        Ok(
            json!({"id":hex(&id),"head":record.head,"revision":record.revision,
            "rows":rows,"older":(first != 0 && first < last).then(||hex(&record.events[first].event)),
            "newer":(last != 0 && last < record.events.len()).then(|| record.events[last - 1])}),
        )
    }

    pub(in crate::ordered_dialog::runtime2) fn group_file_card(&self, record: &Record, event: Id, copies: &[db::group_attachments::Copy]) -> Result<Value> {
        use db::group_attachments::State;
        use kilogram_protocol::group_files_v1::LeafIdentity;
        let (file, descriptor) = self.group_file_descriptor(record.id(), event)?;
        let member = |leaf: &Signed<group::Leaf>| LeafIdentity::from_leaf(leaf).ok();
        let can_download = record.phase == Phase::Active
            && record.local.as_ref().and_then(member).is_some_and(|leaf| file.audience.contains(&leaf))
            && record.roster.iter().any(|leaf| member(leaf) == Some(descriptor.scope.author));
        let copy = copies.iter().find(|copy| copy.scope.group == record.id() && copy.state.event() == Some(event));
        let (status, downloaded) = match copy.map(|copy| &copy.state) {
            Some(State::Sent(_)) => ("local", descriptor.metadata.size()),
            Some(State::Verified { .. }) => ("verified", descriptor.metadata.size()),
            Some(State::Download(download)) => {
                let done = (0..descriptor.binding().chunk_count()).filter(|index| download.has(*index))
                    .map(|index| descriptor.binding().chunk_len(index).unwrap_or_default() as u64).sum();
                let status = match download.problem {
                    Some(db::DownloadProblem::Unavailable) => "unavailable",
                    Some(db::DownloadProblem::Integrity) => "integrity",
                    Some(db::DownloadProblem::Cleanup) => "cleanup",
                    Some(db::DownloadProblem::Storage) => "storage",
                    None if download.paused => "paused",
                    None if !can_download => "blocked",
                    None => "downloading",
                };
                (status, done)
            }
            Some(State::Retiring { cleanup_failed: true, .. }) => ("cleanup", 0),
            Some(State::Retiring { .. }) => ("retiring", 0),
            _ if can_download => ("available", 0),
            _ => ("blocked", 0),
        };
        let verification_reported = copy.is_some_and(|copy| matches!(copy.state,
            State::Verified { reported: Some(head), .. } if head == record.head));
        Ok(json!({
            "name":descriptor.metadata.name(),"size":descriptor.metadata.size(),
            "can_download":can_download,"downloaded":downloaded,"status":status,
            "object":copy.map(|copy|hex(&copy.object)),"revision":copy.map(|copy|copy.revision),
            "attachment":hex(&descriptor.attachment_id),
            "verification_reported":verification_reported,
            "verified":file.verified.iter().map(|leaf| identity(leaf.peer)).collect::<Vec<_>>(),
        }))
    }

    pub(in crate::ordered_dialog::runtime2) fn group_request(
        &self,
        id: Id,
        head: Head,
        request: group::RequestId,
        text: &str,
    ) -> Result<Option<Id>> {
        ensure!(!self.repository.group_retired(id)?, "Этот архив уже удалён");
        if let Some(result) = self.repository.group_request(id, request)? {
            ensure!(
                result.intent == send_intent_digest(head, text),
                "Идентификатор отправки уже связан с другим сообщением"
            );
            return Ok(Some(result.event));
        }
        Ok(None)
    }

    pub(in crate::ordered_dialog::runtime2) fn group_attachment(
        &self,
        id: Id,
        head: Head,
    ) -> Result<Value> {
        self.group_record_exact(id, head)?;
        Ok(json!({"status":"GroupAttachmentsUnsupported"}))
    }
}
