use super::*;
use crate::vault::indexed_dialog::runtime2::{self, HEAD_BYTES, SPEC_BYTES};

const INDEX_PREFIX: u8 = 0x80;
const BATCH: usize = 8;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) enum Entry {
    Selection { domain: Domain, target: Intent },
    Actor { domain: Domain, actor: Id },
}

impl Entry {
    fn key(self) -> Result<Key> {
        let value_key = match self {
            Self::Selection { domain, target } => selection_key(OwnSlot {
                domain,
                actor: [0; 32],
                target: target.target,
            })?,
            Self::Actor { domain, actor } => watermark_key(domain, actor)?,
        };
        let mut key = state_key(b"kg:vault:reaction-reclamation/v1", &value_key.bytes)?;
        key.bytes[0] = INDEX_PREFIX;
        Ok(key)
    }

    fn domain(self) -> Domain {
        match self {
            Self::Selection { domain, .. } | Self::Actor { domain, .. } => domain,
        }
    }
}

impl RuntimeRepository {
    pub fn reaction_reclaim_batch(&self, after: Option<Id>) -> Result<(Option<Id>, Option<Id>)> {
        if !self.store.root.layout.reactions() {
            return Ok((None, None));
        }
        self.read_groups(|work| work.reaction_reclaim_batch(after))
    }
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>>
    Work<'_, N, V>
{
    pub(super) fn track_selection(
        &mut self,
        domain: Domain,
        mut intent: Intent,
        present: bool,
    ) -> Result<()> {
        intent.choice = None;
        let entry = Entry::Selection {
            domain,
            target: intent,
        };
        self.track_reaction_entry(entry, present)
    }

    pub(super) fn track_watermark(&mut self, domain: Domain, actor: Id) -> Result<()> {
        self.track_reaction_entry(Entry::Actor { domain, actor }, true)
    }

    fn track_reaction_entry(&mut self, entry: Entry, present: bool) -> Result<()> {
        if present {
            self.reaction_write(entry.key()?, &entry)
        } else {
            self.reaction_remove(entry.key()?)
        }
    }

    fn reaction_reclaim_batch(&mut self, after: Option<Id>) -> Result<(Option<Id>, Option<Id>)> {
        let mut first = after.unwrap_or([0; 32]);
        first[0] = INDEX_PREFIX;
        let root = types::REACTION_ROOT;
        let keys = self
            .tree
            .range(root as u16, self.root.roots[root], first, BATCH + 1)?;
        let mut examined = 0;
        for node in keys {
            let id = node.prefix;
            if id[0] != INDEX_PREFIX || Some(id) == after {
                continue;
            }
            if self.reaction_reclaim_entry(id)?.is_some() {
                return Ok((Some(id), Some(id)));
            }
            examined += 1;
            if examined == BATCH {
                return Ok((Some(id), None));
            }
        }
        Ok((None, None))
    }

    fn reaction_reclaim_entry(&mut self, id: Id) -> Result<Option<Entry>> {
        if id[0] != INDEX_PREFIX {
            return Err(Error::Conflict);
        }
        let key = Key::hash(contacts::MAX_CONTEXTS as u8, Namespace::Reaction, id)?;
        let Some(entry) = self.reaction_read::<Entry>(key)? else {
            return Ok(None);
        };
        if entry.key()? != key {
            return Err(Error::Integrity("reaction reclaim binding"));
        }
        if self.reaction_projection_current(entry)? {
            return Ok(None);
        }
        if let Entry::Selection { domain, target } = entry {
            let slot = OwnSlot {
                domain,
                actor: [0; 32],
                target: target.target,
            };
            let rows: Selections = self
                .reaction_read(selection_key(slot)?)?
                .unwrap_or_default();
            for row in rows.iter() {
                let slot = OwnSlot {
                    actor: row.actor,
                    ..slot
                };
                let desired: Option<RequestOutcome> = self.reaction_read(desired_key(slot)?)?;
                if desired.is_some_and(|desired| {
                    matches!(
                        desired.state,
                        RequestState::Desired
                            | RequestState::Queued
                            | RequestState::Materialized(_)
                    )
                }) {
                    return Ok(None);
                }
            }
        }
        Ok(Some(entry))
    }

    fn reaction_projection_current(&mut self, entry: Entry) -> Result<bool> {
        let domain = entry.domain();
        let target = match entry {
            Entry::Selection { target, .. } => Some(target),
            Entry::Actor { .. } => None,
        };
        if let Some(room) = domain.room() {
            let Some(record) = self.group_record(room)? else {
                return Ok(false);
            };
            if record.phase != groups::Phase::Active {
                return Ok(false);
            }
            let tag = self.group_revision_tag(&record)?;
            if room_domain(&record, &tag)? != domain {
                return Ok(false);
            }
            return target.map_or(Ok(true), |intent| {
                self.check_room_reaction_target(&record, &tag, intent)
            });
        }
        let Domain::Direct { context, .. } = domain else {
            return Err(Error::Integrity("reaction reclaim domain"));
        };
        let legacy = 0..self.root.context_count() as u8;
        let scoped = self
            .root
            .contacts
            .as_ref()
            .and_then(|root| root.scoped.as_ref())
            .into_iter()
            .flat_map(|directory| directory.slots())
            .map(|slot| slot.tag());
        let c = legacy
            .chain(scoped)
            .find(|&c| self.root.context_id(c).ok() == Some(context));
        let Some(c) = c else { return Ok(false) };
        let Some(head) = self.get(runtime2::key(c, b"head")?)? else {
            return Ok(false);
        };
        let head: RuntimeHead = runtime2::unpack(&head, HEAD_BYTES)?;
        if head.dialog.is_none() || head.epoch.is_none() {
            return Ok(false);
        }
        let spec = self
            .get(runtime2::key(c, b"spec")?)?
            .ok_or(Error::Integrity("reaction reclaim context"))?;
        let spec: RuntimeContextSpec = runtime2::unpack(&spec, SPEC_BYTES)?;
        if direct_domain(&spec, &head)? != domain {
            return Ok(false);
        }
        target.map_or(Ok(true), |intent| {
            self.check_direct_reaction_target(c, &spec, &head, intent)
        })
    }

    pub(in crate::vault::indexed_dialog) fn check_reaction_reclaim(&mut self, id: Id) -> Result<()> {
        if self.reaction_reclaim_entry(id)?.is_none() {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn apply_reaction_reclaim(&mut self, id: Id) -> Result<()> {
        let entry = self.reaction_reclaim_entry(id)?.ok_or(Error::Conflict)?;
        match entry {
            Entry::Actor { domain, actor } => {
                self.reaction_remove(watermark_key(domain, actor)?)?
            }
            Entry::Selection { domain, target } => {
                let slot = OwnSlot {
                    domain,
                    actor: [0; 32],
                    target: target.target,
                };
                let key = selection_key(slot)?;
                let rows: Selections = self.reaction_read(key)?.unwrap_or_default();
                for row in rows.iter() {
                    let slot = OwnSlot {
                        actor: row.actor,
                        ..slot
                    };
                    if self.has_funded_clear(slot)? {
                        self.spend_clear_fund(slot)?;
                    }
                }
                if let Domain::Group { room, head, .. } = domain
                    && let Some(record) = self.group_record(room)?
                    && record.head == head
                {
                    for _ in rows.iter() {
                        self.update_group_clear_reserve(&record, true, false)?;
                    }
                }
                let active = state_key(b"kg:vault:reaction-active-count/v1", &[])?;
                let used: u32 = self.reaction_read(active)?.unwrap_or(0);
                let used = used
                    .checked_sub(rows.len() as u32)
                    .ok_or(Error::Integrity("reaction active count"))?;
                self.reaction_write(active, &used)?;
                self.reaction_remove(key)?;
            }
        }
        self.reaction_remove(entry.key()?)
    }
}
