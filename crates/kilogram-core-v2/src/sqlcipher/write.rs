use super::*;

impl Shared {
    // All handles of a profile share this fence, including cursors. A failed
    // COMMIT can have an ambiguous durable result even in autocommit mode.
    pub(super) fn atomic<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> std::result::Result<T, CommitError> {
        if self.uncertain.get() {
            return Err(CommitError::Unknown(anyhow::anyhow!("reopen required")));
        }
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)
            .map_err(|e| CommitError::Refused(e.into()))?;
        let value = match f(&tx) {
            Ok(value) => value,
            Err(error) => {
                drop(tx);
                if !self.db.is_autocommit() {
                    self.uncertain.set(true);
                    return Err(CommitError::Unknown(error));
                }
                return Err(error
                    .downcast::<CommitError>()
                    .unwrap_or_else(CommitError::Refused));
            }
        };
        if let Err(e) = tx.commit() {
            self.uncertain.set(true);
            return Err(CommitError::Unknown(e.into()));
        }
        #[cfg(test)]
        if self.lose_commit_reply.replace(false) {
            self.uncertain.set(true);
            return Err(CommitError::Unknown(anyhow::anyhow!(
                "lost commit response"
            )));
        }
        Ok(value)
    }
}

impl Database {
    pub(super) fn commit_all(&self, updates: &mut [Update<'_, Rows>]) -> CommitResult {
        let mut scopes = BTreeSet::new();
        if !(1..=MAX_READY).contains(&updates.len())
            || updates.iter().any(|u| {
                !self.owns(u.dialog)
                    || u.expected != u.dialog.state.revision
                    || !scopes.insert(u.dialog.state.scope)
            })
        {
            return Err(CommitError::Conflict);
        }
        let states = self.0.atomic(|tx| {
            let mut next = Vec::with_capacity(updates.len());
            for u in updates.iter() {
                next.push(u.dialog.stage(tx, &u.messages)?);
            }
            Ok(next)
        })?;
        for (u, state) in updates.iter_mut().zip(states) {
            u.dialog.state = state;
        }
        Ok(())
    }
}

impl Rows {
    fn append(
        &self,
        tx: &Transaction<'_>,
        frontier: &mut Frontier,
        other: u64,
        record: Record,
        envelope: Option<&Envelope>,
    ) -> Result<()> {
        let row = &record.original.row;
        let n = row.number;
        ensure!(
            frontier.number.checked_add(1) == Some(n)
                && row.previous == frontier.event
                && (1..=MAX_TEXT).contains(&row.text.len()),
            CommitError::Conflict
        );
        let outgoing = envelope.is_some();
        let tag = self.row_tag(outgoing, &record, true)?;
        let payload = Zeroizing::new(postcard::to_allocvec(&(
            row.previous,
            &row.text,
            &record.original.signature,
        ))?);
        tx.prepare_cached(
            "INSERT INTO messages(dialog,outgoing,n,request,event,wire,payload,binding,pos,stamp)
             VALUES(?,?,?,?,?,?,?,?,?,COALESCE(?,unixepoch()))",
        )?
        .execute(params![
            self.state.id,
            outgoing,
            n.to_be_bytes(),
            row.request,
            record.event,
            record.wire,
            payload.as_slice(),
            tag,
            frontier
                .number
                .checked_add(other)
                .context("history full")?
                .to_be_bytes(),
            if outgoing {
                None
            } else {
                self.arrivals.get(&n)
            }
        ])?;
        if let Some(wire) = envelope {
            ensure!(
                wire.number == n && wire.bytes.len() <= MAX_BYTES,
                "envelope mismatch"
            );
            tx.prepare_cached("INSERT INTO outbox(dialog,n,envelope) VALUES(?,?,?)")?
                .execute(params![
                    self.state.id,
                    n.to_be_bytes(),
                    postcard::to_allocvec(wire)?
                ])?;
        }
        *frontier = Frontier {
            number: n,
            event: Some(record.event),
        };
        Ok(())
    }

    fn stage(&self, tx: &Transaction<'_>, messages: &Messages<'_>) -> Result<State> {
        ensure!(
            Profile::generation(self.inner.local, self.state.peer, messages.session)?
                == self.state.scope,
            "wrong session"
        );
        let mut prefix = self.state.prefix;
        for row in messages.received {
            #[cfg(all(windows, feature = "direct"))]
            if let Some(token) = crate::direct::files::attachment(&row.original.row.text) {
                files::enqueue(tx, self.state.scope, token, &row.original.row.text)?;
            }
            self.append(
                tx,
                &mut prefix.received,
                prefix.sent.number,
                row.record()?,
                None,
            )?;
        }
        for row in messages.sent {
            self.append(
                tx,
                &mut prefix.sent,
                prefix.received.number,
                row.record()?,
                Some(&row.envelope),
            )?;
        }
        #[cfg(all(windows, feature = "direct"))]
        if !messages.sent.is_empty()
            && let Some((token, content)) = &self.upload
        {
            ensure!(messages.sent.len() == 1, "ambiguous attachment");
            files::insert(tx, self.state.scope, *token, content)?;
        }
        if self.clear_draft && !messages.sent.is_empty() {
            tx.execute(
                "UPDATE contacts SET draft='' WHERE scope=? AND draft<>''",
                [self.state.scope],
            )?;
        }
        prefix.outstanding = prefix
            .outstanding
            .checked_add(messages.sent.len())
            .context("outbox overflow")?;
        let bytes = pickle(messages.session)?;
        let tag = self.inner.session_tag(self.state.scope, prefix, &bytes)?;
        ensure!(
            tx.execute(
                "UPDATE sessions SET state=?,binding=? WHERE dialog=?",
                params![bytes.as_slice(), tag, self.state.id]
            )? == 1,
            "missing session"
        );
        self.advance(tx, prefix)
    }

    fn advance(&self, tx: &Transaction<'_>, prefix: Prefix) -> Result<State> {
        let mut next = self.state;
        next.prefix = prefix;
        next.revision = next.revision.checked_add(1).context("revision overflow")?;
        let blob = self
            .inner
            .encode_prefix(next.scope, next.peer, next.revision, prefix)?;
        ensure!(
            tx.execute(
                "UPDATE dialogs SET revision=?,prefix=? WHERE id=? AND scope=? AND revision=?",
                params![
                    next.revision,
                    blob,
                    next.id,
                    next.scope,
                    self.state.revision
                ]
            )? == 1,
            CommitError::Conflict
        );
        Ok(next)
    }

    fn proof(&self, tx: &Transaction<'_>, proof: Proof) -> Result<i64> {
        tx.prepare_cached("INSERT INTO proofs(dialog,proof,observed) VALUES(?,?,unixepoch())")?
            .execute(params![self.state.id, postcard::to_allocvec(&proof)?])?;
        Ok(tx.last_insert_rowid())
    }

    fn settle(
        &self,
        tx: &Transaction<'_>,
        prefix: &mut Prefix,
        id: i64,
        ack: &Receipt,
    ) -> Result<()> {
        let n = ack.number.to_be_bytes();
        ensure!(
            tx.prepare_cached(
                "UPDATE messages SET proof=?
          WHERE dialog=? AND outgoing=1 AND n=? AND event=? AND wire=? AND proof IS NULL"
            )?
            .execute(params![id, self.state.id, n, ack.event, ack.envelope])?
                == 1,
            CommitError::Conflict
        );
        ensure!(
            tx.prepare_cached("DELETE FROM outbox WHERE dialog=? AND n=?")?
                .execute(params![self.state.id, n])?
                == 1,
            "missing debt"
        );
        prefix.outstanding = prefix
            .outstanding
            .checked_sub(1)
            .context("debt underflow")?;
        prefix.highest_proven = prefix.highest_proven.max(ack.number);
        Ok(())
    }

    pub(super) fn apply(&mut self, expected: i64, change: Change<'_>) -> CommitResult {
        if self.state.revision != expected {
            return Err(CommitError::Conflict);
        }
        self.state = self.inner.atomic(|tx| {
            let mut prefix = self.state.prefix;
            match change {
                Change::Messages(m) => return self.stage(tx, &m),
                Change::Receipts(proofs) => {
                    for ack in proofs {
                        let id = self.proof(tx, Proof::One(ack.clone()))?;
                        self.settle(tx, &mut prefix, id, &ack)?;
                    }
                }
                Change::Range { proof, accepted } => {
                    let id = self.proof(tx, Proof::Range(proof.clone()))?;
                    for (n, event, wire) in accepted {
                        self.settle(tx, &mut prefix, id, &proof.project(n, (event, wire))?)?;
                    }
                }
                Change::Delete {
                    outgoing,
                    number,
                    event,
                } => {
                    let record = self.record(outgoing, number)?;
                    ensure!(record.event == event, CommitError::Conflict);
                    let tag = self.row_tag(outgoing, &record, false)?;
                    ensure!(
                        tx.execute(
                            "UPDATE messages SET payload=NULL,binding=?
                        WHERE dialog=? AND outgoing=? AND n=? AND event=? AND payload IS NOT NULL",
                            params![tag, self.state.id, outgoing, number.to_be_bytes(), event]
                        )? == 1,
                        CommitError::Conflict
                    );
                }
            }
            self.advance(tx, prefix)
        })?;
        Ok(())
    }

    pub(super) fn mark(&mut self, read: u64) -> Result<()> {
        ensure!(
            self.state.read <= read && read <= self.state.prefix.received.number,
            "invalid read marker"
        );
        if read == self.state.read {
            return Ok(());
        }
        self.inner.atomic(|tx| {
            let count = tx.execute(
                "UPDATE dialogs SET read_through=?
                 WHERE id=? AND revision=? AND read_through=?",
                params![
                    read.to_be_bytes(),
                    self.state.id,
                    self.state.revision,
                    self.state.read.to_be_bytes()
                ],
            )?;
            ensure!(count == 1, CommitError::Conflict);
            Ok(())
        })?;
        self.state.read = read;
        Ok(())
    }
}
