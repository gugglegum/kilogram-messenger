//! Profile commands shared by every storage provider.
use super::*;
use storage::{Binding, Messages, ProfileStore, Update};

impl Profile {
    pub(crate) fn binding(&self, scope: Id) -> Binding<'_> {
        Binding {
            local: self.signer.device_id(),
            peer: self.peer,
            scope,
            key: &self.storage_key,
        }
    }
}

/// Empty outgoing explicitly flushes this dialog's buffered incoming messages.
pub struct Ready<'a, D: DialogStore> {
    pub owner: &'a mut Dialog<D>,
    pub outgoing: Vec<(Request, String)>,
}

pub trait ProfileCommands: ProfileStore {
    fn create_dialog(&self, profile: Profile, session: Session) -> Result<Dialog<Self::Dialog>> {
        let scope = profile.scope(&session)?;
        let storage = self.insert(profile.binding(scope), &session)?;
        Ok(Dialog::new(profile, scope, storage, session))
    }

    fn open_dialog(&self, profile: Profile, scope: Id) -> Result<Dialog<Self::Dialog>> {
        let (storage, session) = self.load(profile.binding(scope))?;
        ensure!(profile.scope(&session)? == scope, "wrong generation");
        Ok(Dialog::new(profile, scope, storage, session))
    }

    fn commit_ready(&self, ready: Vec<Ready<'_, Self::Dialog>>) -> Result<Vec<Vec<Id>>> {
        ensure!((1..=MAX_READY).contains(&ready.len()), "invalid group size");
        let mut scopes = BTreeSet::new();
        let mut changes = Vec::new();
        let mut results = Vec::new();
        for Ready { owner, outgoing } in ready {
            owner.ready()?;
            ensure!(
                self.owns(&owner.storage) && scopes.insert(owner.scope),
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
        let outcome = {
            let mut updates: Vec<_> = changes
                .iter_mut()
                .map(|(owner, sent, session)| Update {
                    expected: owner.revision,
                    dialog: &mut owner.storage,
                    messages: Messages {
                        received: &owner.pending,
                        sent,
                        session,
                    },
                })
                .collect();
            self.commit_group(&mut updates)
        };
        if let Err(error) = outcome {
            if matches!(error, CommitError::Unknown(_)) {
                for (owner, _, _) in changes {
                    owner.blocked = true;
                }
            }
            return Err(error.into());
        }
        for (owner, _, session) in changes {
            owner.accept(session);
        }
        Ok(results)
    }
}

impl<P: ProfileStore> ProfileCommands for P {}
