use super::*;
use crate::direct::{Contact, Route};

impl WindowsProfile {
    pub(crate) fn stage(&self, contact: Contact, session: &Session) -> Result<()> {
        let db = &self.database.0;
        let peer = contact.remote;
        ensure!(
            Profile::generation(db.local, peer.device, session)? == contact.scope,
            "wrong session"
        );
        let bytes = pickle(session)?;
        db.atomic(|tx| {
            tx.execute(
                "INSERT INTO contacts(scope,peer,endpoint,port,transcript,pending,ip)
                 VALUES(?,?,?,?,?,?,?)",
                params![
                    contact.scope,
                    postcard::to_allocvec(&peer.device)?,
                    peer.endpoint,
                    peer.port,
                    contact.transcript,
                    bytes.as_slice(),
                    peer.ip.octets()
                ],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    // Only the route directory is needed for startup. No session or text.
    pub(crate) fn routes(&self) -> Result<Vec<(Contact, bool, bool)>> {
        let db = &self.database.0;
        db.check()?;
        let mut stmt = db.db.prepare(
            "SELECT c.scope,c.peer,c.endpoint,c.port,c.transcript,c.pending IS NULL,
            EXISTS(SELECT 1 FROM outbox o WHERE o.dialog=d.id),c.ip
            FROM contacts c LEFT JOIN dialogs d ON d.scope=c.scope",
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
            ));
        }
        Ok(items)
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
