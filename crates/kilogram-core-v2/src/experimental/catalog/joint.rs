//! Atomic profile transaction for validated logical updates.
use super::*;
use crate::{
    CommitError,
    experimental::Backend,
    storage::{CommitResult, ProfileStore, Update},
};

impl Catalog {
    pub(super) fn atomic(&self, jobs: &mut [Update<'_, Backend>]) -> CommitResult {
        let mut scopes = BTreeSet::new();
        if !(2..=crate::MAX_READY).contains(&jobs.len()) {
            return Err(CommitError::Conflict);
        }
        for job in &*jobs {
            job.dialog.preflight(job.expected)?;
            let reg = job
                .dialog
                .registration
                .as_ref()
                .ok_or(CommitError::Conflict)?;
            if !self.owns(job.dialog) || !scopes.insert(reg.card.scope) {
                return Err(CommitError::Conflict);
            }
        }
        if let Err(error) = self.install(jobs) {
            if jobs.iter().any(|job| job.dialog.available().is_err()) {
                return Err(CommitError::Unknown(error));
            }
            return Err(CommitError::Refused(error));
        }
        for job in jobs {
            job.dialog.revision += 1;
            job.dialog.store.uncertain = false;
        }
        Ok(())
    }

    fn install(&self, jobs: &mut [Update<'_, Backend>]) -> Result<()> {
        let mut batches = Vec::new();
        for job in &mut *jobs {
            let backend = &mut job.dialog;
            backend
                .store
                .rotate(&mut backend.history, job.messages.sent.len())?;
            batches.push(backend.change_batch(&job.messages)?);
        }
        let mut staged = Vec::new();
        let mut parts = Vec::new();
        let mut dirty = Vec::new();
        for (job, batch) in jobs.iter().zip(&batches) {
            let reg = job
                .dialog
                .registration
                .as_ref()
                .context("missing catalog")?;
            if !reg.card.needs_refresh {
                let mut card = reg.card;
                card.needs_refresh = true;
                dirty.push(card);
            }
            let (stage, part) = job.dialog.store.stage_joint(batch)?;
            staged.push(stage);
            parts.push(part);
        }
        for job in &mut *jobs {
            job.dialog.store.uncertain = true;
        }
        #[cfg(test)]
        if jobs.iter().any(|j| {
            matches!(
                j.dialog.store.fault,
                Some(crate::experimental::store::Fault::BeforeSync)
            )
        }) {
            anyhow::bail!("before joint commit")
        }
        #[cfg(not(feature = "redb-control"))]
        self.0.commit(parts, dirty)?;
        #[cfg(feature = "redb-control")]
        {
            let mut log = self.0.log.lock()?;
            let group = crate::experimental::store::append::Record::Group(parts);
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
        if jobs.iter().any(|j| {
            matches!(
                j.dialog.store.fault,
                Some(crate::experimental::store::Fault::AfterSync)
            )
        }) {
            anyhow::bail!("after joint commit")
        }
        for (job, frame) in jobs.iter_mut().zip(staged) {
            job.dialog
                .registration
                .as_mut()
                .context("missing catalog")?
                .card
                .needs_refresh = true;
            job.dialog.store.install_joint(frame);
        }
        for (job, batch) in jobs.iter_mut().zip(batches) {
            job.dialog.apply(batch, job.messages.received)?;
        }
        Ok(())
    }
}
