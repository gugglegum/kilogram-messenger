use super::*;
use db::revisions::Location;
use kilogram_protocol::revisions_v1 as revision;
use owner::{Owner2, Purpose2};
use serde_json::{Value as Json, json};

impl Owner2 {
    pub(super) fn direct_revision_status(
        &mut self,
        c: u8,
        intent: &revision::Revision,
    ) -> Result<Json> {
        intent.check()?;
        let Some((receipt, body)) = self.repository.request_body(c, intent.request)? else {
            return Ok(json!({"state":"absent"}));
        };
        let original = db::HistoryRevision::from_revision(intent)?;
        ensure!(
            matches!(body, db::HistoryBody::Revision(saved) | db::HistoryBody::ReplyRevision(saved) if saved == original),
            "Идентификатор редакции уже связан с другим запросом"
        );
        let terminal = self.repository.revision_terminal(c, intent.request)?;
        let state = match (terminal, receipt.event) {
            (true, _) => "terminal",
            (false, Some(_)) => "event",
            (false, None) => "queued",
        };
        let delivery = if receipt.event.is_some() {
            self.repository.request_delivery(c, intent.request)?
        } else {
            None
        };
        Ok(
            json!({"state":state,"event":receipt.event.map(|event|hex(&event)),
            "queue_sequence":receipt.queue_sequence,"delivery":delivery}),
        )
    }

    pub(super) fn queue_direct_revision(
        &mut self,
        c: u8,
        intent: revision::Revision,
    ) -> Result<Json> {
        let status = self.direct_revision_status(c, &intent)?;
        if status["state"] != "absent" {
            return Ok(status);
        }
        let (snapshot, current) = self.require(c, false)?;
        self.current_revision_support(&snapshot, &current)?;
        let reply = self.repository.history_point(c, intent.original.event)?.is_some_and(|row| row.reply.is_some());
        let revision = db::HistoryRevision::from_revision(&intent)?;
        let fence = snapshot.fence(now()?);
        let operation = if reply {
            self.current_reply_support(&snapshot, &current)?;
            db::RuntimeOperation::QueueReplyRevision { context: c, fence, revision }
        } else {
            db::RuntimeOperation::QueueRevision { context: c, fence, revision }
        };
        self.commit(
            &snapshot,
            operation,
            Purpose2::Local,
            (0, 0),
        )?;
        self.direct_revision_status(c, &intent)
    }

    pub(super) fn direct_version_projection(&self, c: u8, event: Id) -> Result<Json> {
        let Some(chain) = self
            .repository
            .revision_chain(Location::Contact(c), event)?
        else {
            return Ok(Json::Null);
        };
        let tip = chain.tip();
        let text = if let Some(node) = tip {
            let payload = self
                .repository
                .direct_revision_payload(c, node.event)?
                .context("Версия недоступна")?;
            match payload.operation {
                revision::Operation::Edit(text) => Some(text),
                revision::Operation::Retract => None,
            }
        } else {
            None
        };
        Ok(
            json!({"event":hex(&chain.current()),"version":tip.map_or(0, |node|node.version),
            "text":text,"retracted":tip.is_some_and(|node|node.retracted),"conflict":chain.conflict.is_some()}),
        )
    }

    pub(super) fn direct_version_target(
        &self,
        snapshot: &db::RuntimeSnapshot,
        row: &db::HistoryRow,
    ) -> Result<Json> {
        if row.revision
            || row.attachment.is_some()
            || row.role != snapshot.head.role
            || !snapshot.head.active
            || self.repository.revisions_layout()?.upgrade.is_none()
        {
            return Ok(Json::Null);
        }
        let Some(context) = snapshot.context_ref.map(|reference| reference.context) else {
            return Ok(Json::Null);
        };
        let (Some(dialog), Some(epoch)) = (snapshot.head.dialog, snapshot.head.epoch) else {
            return Ok(Json::Null);
        };
        let Some(original) = self
            .repository
            .direct_revision_original(snapshot.context_ordinal, row.id)?
        else {
            return Ok(Json::Null);
        };
        if original.scope
            != (revision::Scope::Direct {
                context,
                dialog,
                epoch,
            })
            || !matches!(original.author, revision::Author::Direct { role, peer }
                if role == snapshot.head.role && peer.certificate == snapshot.spec.certs[usize::from(role)])
        {
            return Ok(Json::Null);
        }
        let chain = self
            .repository
            .revision_chain(Location::Contact(snapshot.context_ordinal), row.id)?
            .unwrap_or(db::revisions::Chain::new(original, None)?);
        if chain.original != original
            || chain.conflict.is_some()
            || chain.tip().is_some_and(|node| node.retracted)
        {
            return Ok(Json::Null);
        }
        Ok(json!({"original":original,"predecessor":chain.current(),
            "version":chain.tip().map_or(1, |node|node.version + 1),"audience":null}))
    }

    pub(super) fn direct_version_history(
        &mut self,
        c: u8,
        event: Id,
        offset: usize,
        cursor: Option<Id>,
    ) -> Result<Json> {
        let original = self
            .repository
            .history_point(c, event)?
            .context("Исходное сообщение недоступно")?;
        ensure!(
            !original.revision && original.attachment.is_none(),
            "Нужна исходная текстовая строка"
        );
        let location = Location::Contact(c);
        let chain = self.repository.revision_chain(location, event)?;
        check_version_cursor(
            &self.repository,
            location,
            event,
            chain.as_ref(),
            offset,
            cursor,
        )?;
        let size = 1 + chain.as_ref().map_or(0, |chain| chain.history().count());
        ensure!(offset < size, "Страница редакций изменилась");
        let mut rows = Vec::new();
        if offset == 0 {
            rows.push(
                json!({"event":hex(&event),"version":0,"text":original.text,"retracted":false}),
            );
        }
        if let Some(chain) = &chain {
            let own = self.snapshot(c)?.head.role == original.role;
            for node in chain
                .history()
                .skip(offset.saturating_sub(1))
                .take(2 - rows.len())
            {
                let intent = self
                    .repository
                    .direct_revision_payload(c, node.event)?
                    .context("Версия недоступна")?;
                ensure!(node.matches(&chain.original, &intent), "Источник версии изменился");
                let delivery = if own {
                    let stored = self.repository.request_delivery(c, intent.request)? == Some(2);
                    Some(json!({"stored":u8::from(stored),"recipients":1,"ended":0}))
                } else {
                    None
                };
                rows.push(json!({"event":hex(&node.event),"version":node.version,
                    "retracted":matches!(intent.operation, revision::Operation::Retract),
                    "history_disposition":node.disposition,"delivery":delivery,
                    "text":match intent.operation { revision::Operation::Edit(text) => Some(text), revision::Operation::Retract => None }}));
            }
        }
        version_page(
            &self.repository,
            location,
            event,
            chain.as_ref(),
            offset,
            size,
            rows,
        )
    }
}

pub(super) fn check_version_cursor(
    repository: &db::RuntimeRepository,
    location: Location,
    event: Id,
    chain: Option<&db::revisions::Chain>,
    offset: usize,
    cursor: Option<Id>,
) -> Result<()> {
    let expected = if offset == 0 {
        None
    } else {
        Some(repository.revision_cursor(location, event, chain, offset)?)
    };
    ensure!(
        cursor == expected,
        "Страница редакций изменилась. Откройте историю изменений заново"
    );
    Ok(())
}

pub(super) fn version_page(
    repository: &db::RuntimeRepository,
    location: Location,
    event: Id,
    chain: Option<&db::revisions::Chain>,
    offset: usize,
    size: usize,
    mut rows: Vec<Json>,
) -> Result<Json> {
    if rows.len() > 1 && serde_json::to_vec(&rows)?.len() > 40 * 1024 {
        rows.truncate(1);
    }
    let next = offset + rows.len();
    let continuation = (next < size).then_some(next);
    let cursor = continuation
        .map(|next| repository.revision_cursor(location, event, chain, next))
        .transpose()?;
    Ok(
        json!({"original":hex(&event),"versions":rows,"next":continuation,"cursor":cursor.map(|id|hex(&id)),
        "conflict":chain.and_then(|chain|chain.conflict)}),
    )
}

#[cfg(test)]
pub(super) mod pagination_tests {
    use super::*;

    pub(crate) fn cursor(page: &Json) -> Result<Option<Id>> {
        page["cursor"].as_str().map(parse_id).transpose()
    }

    pub(crate) fn row(event: Id, version: u8, text: Option<&str>, retracted: bool, disposition: &str) -> Json {
        json!({"event":hex(&event),"version":version,"text":text,"retracted":retracted,
            "history_disposition":disposition})
    }

    pub(crate) fn pages(
        original: Id,
        expected: &[Json],
        mut fetch: impl FnMut(usize, Option<Id>) -> Result<Json>,
    ) -> Result<Vec<Json>> {
        let mut pages = Vec::new();
        let mut offset = 0;
        let mut token = None;
        loop {
            let page = fetch(offset, token).with_context(|| format!("Owner history page at offset {offset}"))?;
            assert_eq!(page["original"], hex(&original));
            let rows = page["versions"].as_array().context("Version rows")?;
            let end = offset + rows.len();
            assert!((1..=2).contains(&rows.len()) && end <= expected.len());
            for (actual, expected) in rows.iter().zip(&expected[offset..end]) {
                for field in ["event", "version", "text", "retracted", "history_disposition"] {
                    if field == "history_disposition" && actual.get(field).is_none() {
                        assert_eq!(expected[field], "applied");
                    } else {
                        assert_eq!(actual[field], expected[field], "{field} at page {offset}");
                    }
                }
            }
            token = cursor(&page)?;
            assert_eq!(page["next"].as_u64(), (end < expected.len()).then_some(end as u64));
            assert_eq!(token.is_some(), end < expected.len());
            pages.push(page);
            if end == expected.len() { return Ok(pages); }
            offset = end;
        }
    }
}
