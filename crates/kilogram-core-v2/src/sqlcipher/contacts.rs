use super::*;
use crate::direct::{Contact, Route};

impl WindowsProfile {
    pub(crate) fn stage(&self, contact: Contact, session: &Session, alias: &str) -> Result<()> {
        let db = &self.database.0;
        let peer = contact.remote;
        ensure!(
            Profile::generation(db.local, peer.device, session)? == contact.scope,
            "wrong session"
        );
        let bytes = pickle(session)?;
        db.atomic(|tx| {
            tx.execute(
                "INSERT INTO contacts(scope,peer,endpoint,port,transcript,pending,ip,alias)
                 VALUES(?,?,?,?,?,?,?,?)",
                params![
                    contact.scope,
                    postcard::to_allocvec(&peer.device)?,
                    peer.endpoint,
                    peer.port,
                    contact.transcript,
                    bytes.as_slice(),
                    peer.ip.octets(),
                    alias
                ],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    // Only the route directory is needed for startup. No session or text.
    pub(crate) fn routes(&self) -> Result<Vec<(Contact, bool, bool, u64)>> {
        let db = &self.database.0;
        db.check()?;
        let mut stmt = db.db.prepare(
            "SELECT c.scope,c.peer,c.endpoint,c.port,c.transcript,c.pending IS NULL,
            EXISTS(SELECT 1 FROM outbox o WHERE o.dialog=d.id),c.ip, p.through
            FROM contacts c LEFT JOIN dialogs d ON d.scope=c.scope
            LEFT JOIN peer_reads p ON p.scope=c.scope",
        )?;
        let mut rows = stmt.query([])?;
        let mut items = Vec::new();
        while let Some(r) = rows.next()? {
            let remote = Route {
                device: decode(&r.get::<_, Vec<u8>>(1)?)?,
                endpoint: r.get(2)?,
                port: r.get(3)?,
                ip: std::net::Ipv4Addr::from(r.get::<_, [u8; 4]>(7)?),
            };
            items.push((
                Contact {
                    scope: r.get(0)?,
                    remote,
                    transcript: r.get(4)?,
                },
                r.get(5)?,
                r.get(6)?,
                r.get::<_, Option<[u8; 8]>>(8)?
                    .map(u64::from_be_bytes)
                    .unwrap_or_default(),
            ));
        }
        Ok(items)
    }

    // Resolve only the saved incoming boundary, and only on a live contact.
    pub(crate) fn local_read(&self, scope: Id) -> Result<Option<(u64, Id)>> {
        let db = &self.database.0;
        db.check()?;
        let (raw, event): ([u8; 8], Option<Id>) = db.db.query_row(
            "SELECT d.read_through,m.event FROM dialogs d
             LEFT JOIN messages m ON m.dialog=d.id AND m.outgoing=0 AND m.n=d.read_through
             WHERE d.scope=?",
            [scope],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let n = u64::from_be_bytes(raw);
        if n == 0 {
            return Ok(None);
        }
        Ok(Some((n, event.context("missing read boundary")?)))
    }

    pub(crate) fn check_peer_read(&self, scope: Id, through: u64, event: Id) -> Result<()> {
        let db = &self.database.0;
        db.check()?;
        let matches: bool = db.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM dialogs d JOIN messages m ON m.dialog=d.id
             WHERE d.scope=? AND m.outgoing=1 AND m.n=? AND m.event=?)",
            params![scope, through.to_be_bytes(), event],
            |r| r.get(0),
        )?;
        ensure!(through != 0 && matches, "wrong read boundary");
        Ok(())
    }

    pub(crate) fn save_peer_reads(&self, reads: &[(Id, u64)]) -> Result<()> {
        if reads.is_empty() {
            return Ok(());
        }
        self.database.0.atomic(|tx| {
            for &(scope, through) in reads {
                save_peer_read(tx, scope, through)?;
            }
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn activate(&self, identity: &DeviceIdentity, c: Contact) -> Result<()> {
        let db = &self.database.0;
        db.check()?;
        let bytes = Zeroizing::new(db.db.query_row(
            "SELECT pending FROM contacts WHERE scope=? AND transcript=? AND endpoint=?",
            params![c.scope, c.transcript, c.remote.endpoint],
            |r| r.get::<_, Vec<u8>>(0),
        )?);
        let session = Session::from_pickle(serde_json::from_slice(&bytes)?);
        let profile = self.profile(
            DeviceIdentity::from_secret_bytes(identity.secret_bytes()),
            c.remote.device,
        );
        self.database
            .insert_bound(profile.binding(c.scope), &session, true)?;
        Ok(())
    }

    pub(crate) fn forget_pending(&self, scope: Id) -> Result<()> {
        self.database.0.atomic(|tx| {
            ensure!(
                tx.execute(
                    "DELETE FROM contacts WHERE scope=? AND pending IS NOT NULL",
                    [scope]
                )? == 1,
                "not pending"
            );
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn save_draft(&self, scope: Id, text: &str) -> Result<()> {
        ensure!(text.len() <= MAX_TEXT, "draft too long");
        self.database.0.atomic(|tx| {
            ensure!(
                tx.execute(
                    "UPDATE contacts SET draft=? WHERE scope=? AND pending IS NULL",
                    params![text, scope]
                )? == 1,
                "unknown chat"
            );
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn draft(&self, scope: Id) -> Result<String> {
        self.database.0.check()?;
        Ok(self.database.0.db.query_row(
            "SELECT draft FROM contacts WHERE scope=? AND pending IS NULL",
            [scope],
            |r| r.get(0),
        )?)
    }
}

pub(crate) struct Details {
    pub name: String,
    pub pinned: bool,
    pub draft: String,
    pub anchor: Option<(u64, f32)>,
    pub divider: Option<u64>,
    pub last: Option<(String, i64, bool, bool)>,
}
impl WindowsProfile {
    pub(crate) fn details(&self, card: &Card) -> Result<Details> {
        let db = &self.database.0;
        db.check()?;
        let (id, name, pinned, draft, anchor) = db.db.query_row(
            "SELECT d.id,c.alias,c.pinned,substr(c.draft,1,100),c.anchor
             FROM contacts c JOIN dialogs d ON d.scope=c.scope WHERE c.scope=?",
            [card.scope],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, Option<Vec<u8>>>(4)?,
                ))
            },
        )?;
        let anchor = if let Some(raw) = anchor {
            let (pos, event, offset): (u64, Id, f32) = decode(&raw)?;
            let key: Id = db.db.query_row(
                "SELECT event FROM messages WHERE dialog=? AND pos=?",
                params![id, pos.to_be_bytes()],
                |r| r.get(0),
            )?;
            ensure!(key == event && offset.is_finite(), "wrong reading position");
            Some((pos, offset))
        } else {
            None
        };
        let divider = if card.incoming.number > card.read_through {
            Some(
                db.db
                    .query_row(
                        "SELECT pos FROM messages WHERE dialog=? AND outgoing=0 AND n=?",
                        params![id, (card.read_through + 1).to_be_bytes()],
                        |r| r.get::<_, [u8; 8]>(0),
                    )
                    .map(u64::from_be_bytes)?,
            )
        } else {
            None
        };
        let mut stmt = db.db.prepare_cached(
            "SELECT n,request,event,wire,payload,binding,stamp,outgoing,proof IS NOT NULL
             FROM messages WHERE dialog=? ORDER BY pos DESC LIMIT 1",
        )?;
        let mut rows = stmt.query([id])?;
        let last = if let Some(r) = rows.next()? {
            let mine = r.get(7)?;
            let record = db.message(card.scope, mine, r)?;
            let expected = if mine { card.outgoing } else { card.incoming };
            ensure!(
                expected.event == Some(record.event)
                    && record.original.row.number == expected.number,
                "wrong chat preview"
            );
            let text = record.original.row.text.chars().take(100).collect();
            Some((text, r.get(6)?, mine, r.get(8)?))
        } else {
            ensure!(
                card.outgoing.number == 0 && card.incoming.number == 0,
                "missing preview"
            );
            None
        };
        Ok(Details {
            name,
            pinned,
            draft,
            anchor,
            divider,
            last,
        })
    }
    pub(crate) fn pin(&self, scope: Id, pinned: bool) -> Result<()> {
        self.database.0.atomic(|tx| {
            ensure!(
                tx.execute(
                    "UPDATE contacts SET pinned=? WHERE scope=? AND pending IS NULL",
                    params![pinned, scope]
                )? == 1,
                "unknown chat"
            );
            Ok(())
        })?;
        Ok(())
    }
    pub(crate) fn park(
        &self,
        scope: Id,
        anchor: Option<(u64, Id, f32)>,
        draft: &str,
        peer_read: Option<u64>,
    ) -> Result<()> {
        ensure!(draft.len() <= MAX_TEXT, "draft too long");
        self.database.0.atomic(|tx| {
            if let Some((pos, event, offset)) = anchor {
                ensure!(
                    offset.is_finite() && offset.abs() <= 1_000_000.,
                    "bad offset"
                );
                let stored: Id = tx.query_row(
                    "SELECT m.event FROM messages m JOIN dialogs d ON d.id=m.dialog
                     WHERE d.scope=? AND m.pos=?",
                    params![scope, pos.to_be_bytes()],
                    |r| r.get(0),
                )?;
                ensure!(stored == event, "wrong message");
            }
            if let Some(through) = peer_read {
                save_peer_read(tx, scope, through)?;
            }
            let bytes = anchor.map(|a| postcard::to_allocvec(&a)).transpose()?;
            let changed = tx.execute(
                "UPDATE contacts SET draft=?,anchor=? WHERE scope=? AND pending IS NULL",
                params![draft, bytes, scope],
            )?;
            ensure!(changed == 1, "unknown chat");
            Ok(())
        })?;
        Ok(())
    }
}

fn save_peer_read(tx: &Transaction<'_>, scope: Id, through: u64) -> Result<()> {
    tx.execute(
        "INSERT INTO peer_reads(scope,through) VALUES(?,?)
         ON CONFLICT(scope) DO UPDATE SET through=excluded.through
         WHERE peer_reads.through < excluded.through",
        params![scope, through.to_be_bytes()],
    )?;
    Ok(())
}
