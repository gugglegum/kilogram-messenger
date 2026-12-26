//! Commit ready changes from active dialogs in one profile. No timer,
//! background polling or opening idle dialogs to fill the batch.
use super::*;
use crate::{Batch, Request};
use vodozemac::olm::Session;

/// Empty outgoing means an explicit flush of pending incoming data.
pub struct Ready<'a> {
    pub owner: &'a mut Owner,
    pub outgoing: Vec<(Request, String)>,
}

struct Work<'a> {
    owner: &'a mut Owner,
    batch: Batch,
    session: Session,
}

impl Catalog {
    /// All owners must use this very profile database. A single dialog
    /// stays on its local journal. On an uncertain commit reopen the
    /// affected dialogs and retry with exactly the same request IDs.
    pub fn commit_ready(&self, ready: Vec<Ready<'_>>) -> Result<Vec<Vec<Id>>> {
        ensure!((1..=16).contains(&ready.len()), "invalid group size");
        let mut scopes = BTreeSet::new();
        let mut changes = Vec::new();
        let mut results = Vec::new();
        for Ready { owner, outgoing } in ready {
            owner.ready()?;
            let reg = owner.registration.as_ref().context("missing catalog")?;
            ensure!(
                !reg.uncertain
                    && Arc::ptr_eq(&self.0, &reg.catalog)
                    && Arc::ptr_eq(&self.0.counts, &owner.store.counts)
                    && scopes.insert(owner.scope),
                "wrong or duplicate dialog"
            );
            let (ids, plan) = if outgoing.is_empty() {
                (vec![], None)
            } else {
                owner.plan_send(outgoing)?
            };
            results.push(ids);
            if let Some((send, session)) = plan {
                changes.push((owner, send, session));
            } else if !owner.pending.is_empty() {
                let session = Session::from_pickle(owner.session.pickle());
                changes.push((owner, vec![], session));
            }
        }
        if changes.len() < 2 {
            if let Some((owner, send, session)) = changes.pop() {
                owner.commit(send, session)?;
            }
            return Ok(results);
        }
        let mut jobs = Vec::new();
        for (owner, send, session) in changes {
            owner.store.rotate(&mut owner.history, send.len())?;
            let batch = owner.change_batch(send, &session)?;
            jobs.push(Work {
                owner,
                batch,
                session,
            });
        }
        let mut staged = Vec::new();
        let mut parts = Vec::new();
        let mut dirty = Vec::new();
        for job in &jobs {
            let reg = job.owner.registration.as_ref().context("missing catalog")?;
            if !reg.card.needs_refresh {
                let mut card = reg.card;
                card.needs_refresh = true;
                dirty.push(card);
            }
            let (stage, part) = job.owner.store.stage_joint(&job.batch)?;
            staged.push(stage);
            parts.push(part);
        }
        for job in &mut jobs {
            job.owner.store.uncertain = true;
        }
        #[cfg(test)]
        if jobs
            .iter()
            .any(|j| matches!(j.owner.store.fault, Some(crate::store::Fault::BeforeSync)))
        {
            anyhow::bail!("before joint commit")
        }
        #[cfg(not(feature = "redb-control"))]
        self.0.commit(parts, dirty)?;
        #[cfg(feature = "redb-control")]
        {
            let mut log = self.0.log.lock()?;
            let group = crate::store::append::Record::Group(parts);
            if dirty.is_empty() {
                log.append(&self.0.db, group)?;
            } else {
                // A cold catalog reader cannot infer dirty cards from a
                // dialog. Make first use visible atomically in the catalog.
                log.direct(&self.0.db, group, |tx| {
                    for card in dirty {
                        self.0.update(tx, card, false)?;
                    }
                    Ok(())
                })?;
            }
        }
        #[cfg(test)]
        if jobs
            .iter()
            .any(|j| matches!(j.owner.store.fault, Some(crate::store::Fault::AfterSync)))
        {
            anyhow::bail!("after joint commit")
        }
        for (job, frame) in jobs.iter_mut().zip(staged) {
            job.owner
                .registration
                .as_mut()
                .context("missing catalog")?
                .card
                .needs_refresh = true;
            job.owner.store.install_joint(frame);
        }
        for job in &mut jobs {
            job.owner.apply_change(&mut job.batch)?;
        }
        for job in jobs {
            job.owner.session = job.session;
            job.owner.store.uncertain = false;
        }
        Ok(results)
    }
}
