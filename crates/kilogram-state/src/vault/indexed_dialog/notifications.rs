//! Account-local preferences and non-durable effects of readable history commits.
use super::*;
use serde::{Deserialize, Serialize};

const CAP: usize = 2 * 1024;
pub(super) const PREPAID: u64 = CAP as u64 + 1097;
const EFFECT_LIMIT: usize = 16;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum Scope {
    Direct { context: contacts::ContextRef, view: Id },
    Room { id: Id, channel: bool, leaf: Id, device: Id },
}

impl Scope {
    pub fn target(self) -> reading::Target {
        match self {
            Self::Direct { context, .. } => reading::Target::Direct(context),
            Self::Room { id, .. } => reading::Target::Room(id),
        }
    }

    pub fn mute_target(self) -> MuteTarget {
        match self {
            Self::Direct { context, .. } => MuteTarget::Contact(context.relationship),
            Self::Room { id, channel, .. } => MuteTarget::Room { id, channel },
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct Incoming {
    pub scope: Scope,
    pub point: reading::Point,
}

#[derive(Clone, Copy, Default)]
pub struct Effects {
    entries: [Option<Incoming>; EFFECT_LIMIT],
    len: usize,
}

impl std::fmt::Debug for Effects {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("IncomingEffects").field("len", &self.len).finish()
    }
}

impl Effects {
    pub fn iter(&self) -> impl Iterator<Item = Incoming> + '_ {
        self.entries[..self.len].iter().flatten().copied()
    }

    pub(super) fn push(&mut self, incoming: Incoming) {
        if self.len == EFFECT_LIMIT {
            self.entries.rotate_left(1);
            self.len -= 1;
        }
        self.entries[self.len] = Some(incoming);
        self.len += 1;
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum MuteTarget {
    Contact(Id),
    Room { id: Id, channel: bool },
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Preferences {
    incarnation: Id,
    pub revision: u64,
    pub enabled: bool,
    pub sound: bool,
    muted: Vec<MuteTarget>,
}

impl Preferences {
    pub fn muted(&self, target: MuteTarget) -> bool {
        self.muted.binary_search(&target).is_ok()
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub enum Change {
    Enabled(bool),
    Sound(bool),
    Mute { target: MuteTarget, muted: bool },
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub revision: u64,
    pub change: Change,
}

fn key() -> Result<Key> {
    Key::hash(contacts::MAX_CONTEXTS as u8, Namespace::Account,
        history_types::hash_parts(b"kg:notifications/v1", &[]))
}

fn decode(raw: Option<Vec<u8>>, incarnation: Id) -> Result<Preferences> {
    let raw = Zeroizing::new(raw.ok_or(Error::Integrity("notification preferences missing"))?);
    if raw.len() > CAP {
        return Err(Error::Integrity("notification preferences bound"));
    }
    let value: Preferences = postcard::from_bytes(&raw)
        .map_err(|_| Error::Integrity("notification preferences codec"))?;
    let rooms = value.muted.iter().filter(|target| matches!(target, MuteTarget::Room { .. })).count();
    if value.incarnation != incarnation || !value.muted.windows(2).all(|pair| pair[0] < pair[1])
        || rooms > groups::RECORD_LIMIT || value.muted.len() - rooms > 4
        || postcard::to_allocvec(&value).ok().as_deref() != Some(raw.as_slice()) {
        return Err(Error::Integrity("notification preferences binding"));
    }
    Ok(value)
}

impl RuntimeRepository {
    pub fn notification_incarnation(&self) -> Id {
        self.store.root.incarnation
    }

    pub fn notifications_layout(&self) -> Result<groups::Layout> {
        let mut layout = self.forwarding_layout()?;
        layout.upgrade = self.store.root.contacts.as_ref().and_then(|root| root.notifications_upgrade.clone());
        Ok(layout)
    }

    pub fn notification_preferences(&mut self) -> Result<Preferences> {
        if !self.store.root.layout.notifications() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        decode(self.store.get(key()?)?, self.store.root.incarnation)
    }
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>> Work<'_, N, V> {
    pub(super) fn initialize_notifications(&mut self) -> Result<()> {
        if self.get(key()?)?.is_some() {
            return Err(Error::Conflict);
        }
        self.save_notifications(&Preferences {
            incarnation: self.root.incarnation, revision: 0, enabled: false, sound: false, muted: Vec::new(),
        })
    }

    fn load_notifications(&mut self) -> Result<Preferences> {
        if !self.root.layout.notifications() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        decode(self.get(key()?)?, self.root.incarnation)
    }

    fn save_notifications(&mut self, preferences: &Preferences) -> Result<()> {
        let raw = Zeroizing::new(postcard::to_allocvec(preferences).map_err(|_| Error::Bound("notification preferences"))?);
        let reserve = CAP.checked_sub(raw.len()).ok_or(Error::Bound("notification preferences"))?;
        self.put(key()?, &raw, reserve as u64, true)
    }

    fn notification_contact_exists(&mut self, id: Id) -> Result<bool> {
        let Some(root) = self.root.contacts.as_ref() else { return Ok(false) };
        if root.directory.relationships.iter().any(|entry| entry.id == id && entry.peer.is_some()) {
            return Ok(true);
        }
        let slot = root.scoped.as_ref().and_then(|directory| directory.first_slot_for_card(id));
        match slot {
            Some(slot) => self.scoped_ready(slot.tag()),
            None => Ok(false),
        }
    }

    pub(super) fn apply_notifications(&mut self, update: Update) -> Result<()> {
        let mut preferences = self.load_notifications()?;
        if preferences.revision != update.revision {
            return Err(Error::Conflict);
        }
        match update.change {
            Change::Enabled(enabled) => preferences.enabled = enabled,
            Change::Sound(sound) => preferences.sound = sound,
            Change::Mute { target, muted } => {
                let valid = match target {
                    MuteTarget::Contact(id) => self.notification_contact_exists(id)?,
                    MuteTarget::Room { id, channel } => self.group_record(id)?.is_some_and(|record| {
                        record.phase != groups::Phase::Retiring
                            && record.kind().is_ok_and(|kind| (kind == kilogram_protocol::channels_v1::Kind::Channel) == channel)
                    }),
                };
                if !valid {
                    return Err(Error::Conflict);
                }
                match (preferences.muted.binary_search(&target), muted) {
                    (Ok(index), false) => { preferences.muted.remove(index); }
                    (Err(index), true) => preferences.muted.insert(index, target),
                    _ => {}
                }
            }
        }
        preferences.revision = preferences.revision.checked_add(1).ok_or(Error::Bound("notification revision"))?;
        self.save_notifications(&preferences)
    }

    pub(super) fn retire_notification_mute(&mut self, id: Id, channel: bool) -> Result<()> {
        // An unavailable notification setting must not prevent ordinary room retirement.
        let Ok(mut preferences) = self.load_notifications() else { return Ok(()) };
        if let Ok(index) = preferences.muted.binary_search(&MuteTarget::Room { id, channel }) {
            preferences.muted.remove(index);
            preferences.revision = preferences.revision.checked_add(1).ok_or(Error::Bound("notification revision"))?;
            self.save_notifications(&preferences)?;
        }
        Ok(())
    }
}
