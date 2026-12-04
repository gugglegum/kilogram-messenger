use super::*;
use serde_json::{Value, json};

fn identity(peer: Peer) -> Value {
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
        let own = |peer: Peer| peer.account == account.account && peer.device == device;
        let directory = &account.directory;
        let clock_floor = self.group_clock_floor(account.wall_high_water);
        let deadline_wall = now().ok().filter(|wall| *wall >= clock_floor);
        let mut cards = Vec::new();
        for mut record in self.repository.group_records()? {
            if let Some(wall) = deadline_wall
                && let Some(updated) = self.reconcile_group_deadlines(&record, wall)?
            {
                record = updated;
            }
            let invitation = record.pending.as_ref().map(|pending| json!({
                "id":hex(&pending.offer.data.id),
                "target":identity(pending.offer.data.target),
                "audience":pending.offer.data.audience.iter().map(|peer|identity(*peer)).collect::<Vec<_>>(),
                "ready":pending.ready.len(),
                "expires":pending.offer.data.expires
            }));
            let members = record
                .roster
                .iter()
                .map(|member| {
                    let route = if own(member.data.peer) {
                        "Local"
                    } else if record.phase == Phase::Active
                        && self
                            .group_chain_unavailable
                            .contains(&(record.id(), member.data.id))
                    {
                        "ChainUnavailable"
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
                            Some(lease) if lease.connection.alpn() == group::ALPN => "Ready",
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
            cards.push(json!({
                "id":hex(&record.id()),"title":record.genesis.data.title,"head":record.head,
                "phase":record.phase,"revision":record.revision,"creator":identity(record.genesis.data.creator),
                "is_creator":own(record.genesis.data.creator),"members":members,"invitation":invitation,
                "waiting":record.gaps.len(), "can_archive":record.can_archive(),
            }));
        }
        Ok(json!({"supported":true,"groups":cards,"resources":self.resources.snapshot()}))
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
        let visible = record
            .events
            .iter()
            .skip(start)
            .take(end - start)
            .map(|row| row.event)
            .collect::<Vec<_>>();
        let history = self.repository.group_history(id, &visible)?;
        let mut rows = Vec::new();
        let mut used = 0;
        let mut first = end;
        for (id, row) in visible.iter().zip(history).rev() {
            let json = json!({
                "id":hex(id),"head":row.event.data.head,"author":hex(&row.event.author),
                "height":row.height,"waiting":row.waiting,"text":row.event.data.text,
                "request":hex(&row.event.data.request),
                "delivery":row.deliveries.iter().map(|(peer,state)| {
                    let wire = record.debts.iter().find(|debt|debt.event == Some(*id) && debt.target == *peer);
                    json!({"peer":identity(*peer),"state":state,"wire":wire.map(|debt|hex(&debt.wire_id))})
                }).collect::<Vec<_>>()
            });
            used += serde_json::to_vec(&json)?.len() + 1;
            if used > 40 * 1024 {
                ensure!(
                    !rows.is_empty(),
                    "Групповое сообщение выходит за пределы страницы"
                );
                break;
            }
            rows.push(json);
            first -= 1;
        }
        rows.reverse();
        Ok(
            json!({"id":hex(&id),"head":record.head,"revision":record.revision,
            "rows":rows,"older":(first != 0 && first != end).then(||hex(&record.events[first].event))}),
        )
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
