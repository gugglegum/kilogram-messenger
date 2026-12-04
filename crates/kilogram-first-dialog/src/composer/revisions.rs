use super::*;
use kilogram_protocol::{
    channels_v1::Audience,
    groups_v1::{Head, Id},
    revisions_v1 as wire,
};

const EDIT_LIMIT: usize = 4;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum EditAddress {
    Direct(ContextBinding),
    Group { id: String, head: Head },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditTarget {
    pub original: wire::Original,
    pub predecessor: Id,
    pub version: u8,
    pub audience: Option<Audience>,
}

impl EditTarget {
    pub fn bind(
        &self,
        stamp: Stamp,
        request: [u8; 16],
        operation: wire::Operation,
    ) -> wire::Revision {
        let mut bytes = [0; 40];
        bytes[..16].copy_from_slice(&stamp.store);
        bytes[16..32].copy_from_slice(&stamp.slot);
        bytes[32..].copy_from_slice(&stamp.revision.to_be_bytes());
        wire::Revision {
            original: self.original,
            predecessor: self.predecessor,
            version: self.version,
            request,
            edit_stamp: kilogram_protocol::groups_v1::digest(b"editor stamp", &bytes),
            audience: self.audience,
            operation,
        }
    }
    fn validate(&self, address: &EditAddress, binding: &ProfileBinding) -> Result<()> {
        self.bind(
            Stamp {
                store: [1; 16],
                slot: [1; 16],
                revision: 1,
            },
            [1; 16],
            wire::Operation::Retract,
        )
        .check()?;
        match (address, self.original.scope) {
            (EditAddress::Direct(context), wire::Scope::Direct { context: id, .. }) => {
                context.validate()?;
                ensure!(
                    context.context == artifact::hex(&id)
                        && context.account == binding.account
                        && context.incarnation == binding.incarnation,
                    "Edit context binding"
                );
            }
            (
                EditAddress::Group { id, head },
                wire::Scope::Group { id: expected, .. } | wire::Scope::Channel { id: expected, .. },
            ) => {
                ensure!(
                    *id == artifact::hex(&expected) && head.id != [0; 32],
                    "Edit membership binding"
                );
            }
            _ => anyhow::bail!("Edit scope binding"),
        }
        Ok(())
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditSlot {
    pub address: EditAddress,
    pub target: EditTarget,
    pub stamp: Stamp,
    pub text: String,
    pub pending: Option<OriginalRevision>,
}

impl EditSlot {
    pub fn key(&self) -> String {
        artifact::hex(&self.target.original.event)
    }

    pub fn can_continue_to(&self, address: &EditAddress, target: &EditTarget) -> bool {
        let same_conversation = match (&self.address, address) {
            (EditAddress::Direct(a), EditAddress::Direct(b)) => a == b,
            (EditAddress::Group { id: a, .. }, EditAddress::Group { id: b, .. }) => a == b,
            _ => false,
        };
        same_conversation
            && self.target.original == target.original
            && (&self.target != target || &self.address != address)
            && self.pending.as_ref().is_some_and(|prior| match prior.state {
                RevisionResolution::Event(_) => self.stamp.revision > prior.stamp.revision
                    && matches!(prior.intent.operation, wire::Operation::Edit(_)),
                RevisionResolution::Absent | RevisionResolution::Terminal => true,
                RevisionResolution::Queued | RevisionResolution::Unknown => false,
            })
    }
}

impl Drop for EditSlot {
    fn drop(&mut self) {
        self.text.zeroize();
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalRevision {
    pub stamp: Stamp,
    pub intent: wire::Revision,
    pub state: RevisionResolution,
}

impl Drop for OriginalRevision {
    fn drop(&mut self) {
        if let wire::Operation::Edit(text) = &mut self.intent.operation {
            text.zeroize();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum RevisionResolution {
    Unknown,
    Absent,
    Queued,
    Event(Id),
    Terminal,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RevisionDrafts {
    migration: String,
    pub(super) slots: BTreeMap<String, EditSlot>,
}

impl RevisionDrafts {
    pub(super) fn validate(&self, epoch: [u8; 16], binding: &ProfileBinding) -> Result<()> {
        canonical(&self.migration)?;
        ensure!(self.slots.len() <= EDIT_LIMIT, "Edit slot capacity");
        for (key, slot) in &self.slots {
            ensure!(
                *key == slot.key()
                    && slot.stamp.store == epoch
                    && slot.stamp.slot != [0; 16]
                    && slot.stamp.revision > 0
                    && slot.text.len() <= GROUP_BODY_CAP,
                "Edit slot stamp"
            );
            slot.target.validate(&slot.address, binding)?;
            if let Some(pending) = &slot.pending {
                pending.intent.check()?;
                ensure!(
                    pending.stamp.store == epoch
                        && pending.stamp.slot == slot.stamp.slot
                        && pending.stamp.revision > 0
                        && pending.stamp.revision <= slot.stamp.revision
                        && pending.intent
                            == slot.target.bind(
                                pending.stamp,
                                pending.intent.request,
                                pending.intent.operation.clone()
                            )
                        && !matches!(pending.state, RevisionResolution::Event(id) if id == [0;32]),
                    "Protected edit original"
                );
            }
        }
        Ok(())
    }
}

impl Document {
    pub(super) fn initialize_revisions(&mut self, migration: String) -> Result<()> {
        canonical(&migration)?;
        if let Some(old) = &self.revisions {
            ensure!(
                old.migration == migration,
                "Edit storage initialization changed"
            );
        } else {
            self.revisions = Some(RevisionDrafts {
                migration,
                slots: BTreeMap::new(),
            });
        }
        Ok(())
    }

    pub(super) fn open_edit(
        &mut self,
        address: EditAddress,
        target: EditTarget,
        text: &str,
    ) -> Result<()> {
        ensure!(text.len() <= GROUP_BODY_CAP, "Edit text size");
        target.validate(&address, &self.binding)?;
        let key = artifact::hex(&target.original.event);
        let slots = &mut self
            .revisions
            .as_mut()
            .context("Edit storage unavailable")?
            .slots;
        if let Some(old) = slots.get(&key) {
            ensure!(
                old.address == address && old.target == target,
                "Сначала завершите сохранённую редакцию прежней версии"
            );
            return Ok(());
        }
        ensure!(
            slots.len() < EDIT_LIMIT,
            "Открыто четыре редакции; завершите одну из них"
        );
        slots.insert(
            key,
            EditSlot {
                address,
                target,
                text: text.to_owned(),
                pending: None,
                stamp: Stamp {
                    store: self.epoch,
                    slot: token()?,
                    revision: 1,
                },
            },
        );
        Ok(())
    }

    fn edit_slot(&mut self, key: &str, stamp: Stamp) -> Result<&mut EditSlot> {
        let slot = self
            .revisions
            .as_mut()
            .and_then(|drafts| drafts.slots.get_mut(key))
            .context("Редактор уже закрыт")?;
        ensure!(
            slot.stamp.store == stamp.store && slot.stamp.slot == stamp.slot && stamp.revision != 0,
            "Редактор изменился"
        );
        Ok(slot)
    }

    pub(super) fn continue_edit(&mut self, expected: &EditSlot, address: EditAddress, target: EditTarget) -> Result<()> {
        target.validate(&address, &self.binding)?;
        let slot = self.edit_slot(&expected.key(), expected.stamp)?;
        ensure!(&*slot == expected && slot.can_continue_to(&address, &target),
            "Черновик или исходная редакция изменились");
        slot.address = address;
        slot.target = target;
        // The conclusively resolved original remains in the owner's request
        // index. A late reply cannot match an empty or subsequently new slot.
        slot.pending = None;
        Ok(())
    }

    pub(super) fn save_edit(&mut self, key: &str, stamp: Stamp, text: &str) -> Result<()> {
        let slot = self.edit_slot(key, stamp)?;
        ensure!(text.len() <= GROUP_BODY_CAP, "Edit text size");
        if stamp.revision == slot.stamp.revision {
            ensure!(slot.text == text, "Edit stamp body conflict");
        }
        if stamp.revision > slot.stamp.revision {
            slot.stamp = stamp;
            slot.text.zeroize();
            slot.text = text.to_owned();
        }
        Ok(())
    }

    pub(super) fn prepare_edit(&mut self, key: &str, original: OriginalRevision) -> Result<()> {
        let slot = self.edit_slot(key, original.stamp)?;
        ensure!(
            original.state == RevisionResolution::Unknown,
            "Edit preparation state"
        );
        if let Some(old) = &slot.pending {
            ensure!(
                old.intent == original.intent
                    && old.stamp == original.stamp
                    && old.state == RevisionResolution::Absent,
                "Проверьте исходную редакцию перед повтором"
            );
        } else {
            ensure!(
                original.stamp.revision <= slot.stamp.revision
                    && (original.stamp != slot.stamp
                        || !matches!(&original.intent.operation,
                    wire::Operation::Edit(text) if text != &slot.text)),
                "Версия редактора изменилась"
            );
        }
        slot.pending = Some(original);
        Ok(())
    }

    pub(super) fn finish_edit(
        &mut self,
        key: &str,
        original: OriginalRevision,
        resolution: RevisionResolution,
    ) -> Result<()> {
        let slot = self.edit_slot(key, original.stamp)?;
        let pending = slot
            .pending
            .as_mut()
            .context("Исходный запрос редакции недоступен")?;
        ensure!(
            pending.intent == original.intent && pending.stamp == original.stamp,
            "Исходный запрос редакции изменился"
        );
        let allowed = matches!(
            (pending.state, resolution),
            (RevisionResolution::Unknown, _)
                | (
                    RevisionResolution::Absent,
                    RevisionResolution::Queued
                        | RevisionResolution::Event(_)
                        | RevisionResolution::Terminal
                )
                | (
                    RevisionResolution::Queued,
                    RevisionResolution::Event(_) | RevisionResolution::Terminal
                )
        ) || pending.state == resolution;
        if allowed {
            pending.state = resolution;
        }
        Ok(())
    }

    pub(super) fn close_edit(&mut self, key: &str, stamp: Stamp) -> Result<()> {
        let slot = self.edit_slot(key, stamp)?;
        ensure!(
            slot.stamp == stamp
                && slot.pending.as_ref().is_none_or(|pending| {
                    matches!(
                        pending.state,
                        RevisionResolution::Absent
                            | RevisionResolution::Event(_)
                            | RevisionResolution::Terminal
                    )
                }),
            "Исходная редакция ещё требует проверки"
        );
        self.revisions
            .as_mut()
            .context("Edit storage unavailable")?
            .slots
            .remove(key);
        Ok(())
    }
}
