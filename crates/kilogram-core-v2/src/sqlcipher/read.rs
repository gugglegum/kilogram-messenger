use super::*;

pub(super) const REQUEST: &str = "SELECT n,request,event,wire,payload,binding FROM messages
             WHERE dialog=? AND outgoing=1 AND request=?";
pub(super) const HISTORY: &str = "SELECT n,request,event,wire,payload,binding FROM messages
             WHERE dialog=? AND outgoing=? AND n<=? ORDER BY n DESC LIMIT 8";
pub(super) const PENDING: &str = "SELECT n FROM outbox WHERE dialog=? AND n>? ORDER BY n LIMIT ?";

impl Rows {
    pub(super) fn row_tag(&self, outgoing: bool, r: &Record, visible: bool) -> Result<[u8; 16]> {
        self.inner
            .message_tag(self.state.scope, outgoing, r, visible)
    }
    fn unpack(&self, outgoing: bool, r: &rusqlite::Row<'_>) -> Result<Record> {
        self.inner.message(self.state.scope, outgoing, r)
    }
}

impl Shared {
    fn message_tag(
        &self,
        scope: Id,
        outgoing: bool,
        r: &Record,
        visible: bool,
    ) -> Result<[u8; 16]> {
        self.tag(&(
            "row",
            scope,
            outgoing,
            r.original.row.number,
            r.original.row.request,
            r.event,
            r.wire,
            visible,
        ))
    }

    pub(super) fn message(
        &self,
        scope: Id,
        outgoing: bool,
        r: &rusqlite::Row<'_>,
    ) -> Result<Record> {
        let number = u64::from_be_bytes(r.get(0)?);
        let request = r.get(1)?;
        let event = r.get(2)?;
        let wire = r.get(3)?;
        let payload: Option<Vec<u8>> = r.get(4)?;
        let tag: [u8; 16] = r.get(5)?;
        let (previous, text, signature) = match payload.as_ref() {
            Some(data) => decode::<(Option<Id>, String, Vec<u8>)>(data)?,
            None => (None, String::new(), Vec::new()),
        };
        let row = Row {
            number,
            request,
            previous,
            text,
        };
        let original = Original { row, signature };
        if payload.is_some() {
            ensure!(
                !original.row.text.is_empty()
                    && original.row.text.len() <= MAX_TEXT
                    && digest(&original)? == event,
                "altered original"
            );
        }
        let record = Record {
            original,
            event,
            wire,
        };
        ensure!(
            tag == self.message_tag(scope, outgoing, &record, payload.is_some())?,
            "wrong message binding"
        );
        Ok(record)
    }
}

impl DialogStore for Rows {
    type Revision = i64;
    fn revision(&self) -> i64 {
        self.state.revision
    }
    fn check(&self) -> Result<()> {
        self.inner.check()
    }
    fn prefix(&self) -> Prefix {
        self.state.prefix
    }

    fn request(&self, request: Request) -> Result<Option<(u64, Id)>> {
        self.check()?;
        let mut stmt = self.inner.db.prepare_cached(REQUEST)?;
        let mut rows = stmt.query(params![self.state.id, request])?;
        rows.next()?
            .map(|r| {
                let record = self.unpack(true, r)?;
                Ok((record.original.row.number, record.event))
            })
            .transpose()
    }

    fn record(&self, sent: bool, n: u64) -> Result<Record> {
        self.check()?;
        let mut stmt = self.inner.db.prepare_cached(
            "SELECT n,request,event,wire,payload,binding FROM messages
             WHERE dialog=? AND outgoing=? AND n=?",
        )?;
        let mut rows = stmt.query(params![self.state.id, sent, n.to_be_bytes()])?;
        self.unpack(sent, rows.next()?.context("missing message")?)
    }

    fn ending_at(&self, sent: bool, n: u64) -> Result<Vec<Record>> {
        self.check()?;
        // At most eight 32 KiB bodies, even if all rows contain maximum text.
        let mut stmt = self.inner.db.prepare_cached(HISTORY)?;
        let mut rows = stmt.query(params![self.state.id, sent, n.to_be_bytes()])?;
        let mut page = Vec::new();
        let mut expected = n;
        while let Some(r) = rows.next()? {
            let item = self.unpack(sent, r)?;
            ensure!(
                expected != 0 && item.original.row.number == expected,
                "history gap"
            );
            expected -= 1;
            page.push(item);
        }
        ensure!(!page.is_empty(), "missing history");
        page.reverse();
        Ok(page)
    }

    fn delivery(&self, n: u64, loaded: Option<&Record>) -> Result<Delivery> {
        self.check()?;
        let owned;
        let record = if let Some(row) = loaded {
            row
        } else {
            owned = self.record(true, n)?;
            &owned
        };
        ensure!(record.original.row.number == n, "wrong ordinal");
        let mut stmt = self.inner.db.prepare_cached(
            "SELECT o.envelope,p.proof,m.proof FROM messages m
             LEFT JOIN outbox o ON o.dialog=m.dialog AND o.n=m.n
             LEFT JOIN proofs p ON p.dialog=m.dialog AND p.id=m.proof
             WHERE m.dialog=? AND m.outgoing=1 AND m.n=? AND m.event=? AND m.wire=?",
        )?;
        let mut rows = stmt.query(params![
            self.state.id,
            n.to_be_bytes(),
            record.event,
            record.wire
        ])?;
        let row = rows.next()?.context("missing delivery")?;
        match (
            row.get::<_, Option<Vec<u8>>>(0)?,
            row.get::<_, Option<Vec<u8>>>(1)?,
            row.get::<_, Option<i64>>(2)?,
        ) {
            (Some(bytes), None, None) => {
                let envelope: Envelope = decode(&bytes)?;
                ensure!(
                    envelope.number == n && digest(&envelope)? == record.wire,
                    "wrong envelope"
                );
                Ok(Delivery::Waiting(envelope))
            }
            (None, Some(bytes), Some(_)) => {
                let ack = match decode::<Proof>(&bytes)? {
                    Proof::One(ack) => ack,
                    Proof::Range(proof) => proof.project(n, (record.event, record.wire))?,
                };
                ensure!(
                    (ack.number, ack.event, ack.envelope) == (n, record.event, record.wire),
                    "wrong proof"
                );
                Ok(Delivery::Done(ack))
            }
            _ => anyhow::bail!("inconsistent delivery"),
        }
    }

    fn pending_after(&self, after: u64, limit: usize) -> Result<Vec<u64>> {
        self.check()?;
        ensure!((1..=MAX_ITEMS).contains(&limit), "invalid page");
        let mut stmt = self.inner.db.prepare_cached(PENDING)?;
        let rows = stmt.query_map(
            params![self.state.id, after.to_be_bytes(), i64::try_from(limit)?],
            |r| Ok(u64::from_be_bytes(r.get(0)?)),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn commit(&mut self, expected: i64, change: Change<'_>) -> CommitResult {
        self.apply(expected, change)
    }
    fn publish_card(&mut self, read: Option<u64>) -> Result<()> {
        self.check()?;
        if let Some(n) = read {
            self.mark(n)?;
        }
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        self.check()
    }
}

#[cfg(all(windows, feature = "direct"))]
impl Rows {
    // Keyset bounds on local positions. Both directions remain independent on wire.
    pub(crate) fn timeline(
        &self,
        start: u64,
        end: u64,
        mut visit: impl FnMut(u64, Record, i64, bool, bool) -> Result<()>,
    ) -> Result<()> {
        self.check()?;
        let mut stmt = self.inner.db.prepare_cached(
            "SELECT n,request,event,wire,payload,binding,pos,stamp,outgoing FROM messages
             WHERE dialog=? AND pos>=? AND pos<? ORDER BY pos",
        )?;
        let mut rows = stmt.query(params![
            self.state.id,
            start.to_be_bytes(),
            end.to_be_bytes()
        ])?;
        for pos in start..end {
            let r = rows.next()?.context("missing local row")?;
            ensure!(
                r.get::<_, [u8; 8]>(6)? == pos.to_be_bytes(),
                "wrong local row"
            );
            let mine = r.get(8)?;
            let record = self.unpack(mine, r)?;
            let done = mine
                && matches!(
                    self.delivery(record.original.row.number, Some(&record))?,
                    Delivery::Done(_)
                );
            visit(pos, record, r.get(7)?, mine, done)?;
        }
        Ok(())
    }
}
