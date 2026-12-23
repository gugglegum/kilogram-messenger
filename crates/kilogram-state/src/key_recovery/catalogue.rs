//! Local catalogue in a sealed recovery publication. These rows are prior
//! observations, never a transport or membership admission.
use super::{PreparedDirect, PreparedRoom};
use crate::StateError;
use kilogram_protocol::{
    groups_v1::{Head, Id, Limited},
    ordered_dialog_v2::{ScopedIdentityScope, ScopedPurpose},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroize;

const CONTACT_LIMIT: usize = crate::indexed_dialog::contacts::MAX_RELATIONSHIPS;
const ROOM_LIMIT: usize = crate::indexed_dialog::groups::RECORD_LIMIT;
const LABEL_BYTES: usize = 120;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum RecoveryCardState {
    Active,
    Pending,
    Removed,
    Blocked,
    Left,
    Closed,
    Unavailable,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecoveryPairAddress {
    pub card: Id,
    pub wire: [Id; 2],
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecoveryContact {
    pub slot: u8,
    pub label: String,
    pub state: RecoveryCardState,
    pub legacy: Option<RecoveryPairAddress>,
    pub scoped: Option<RecoveryPairAddress>,
    /// An invitation observed locally before the Owner had allocated any C.
    /// Recovery preserves its label and card only, never its bearer ticket.
    pub pending_scoped_card: Option<Id>,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum RecoveryRoomRole {
    Creator,
    Member,
    Publisher,
    Reader,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecoveryRoom {
    pub room: Id,
    pub genesis_digest: Id,
    pub head: Head,
    pub title: String,
    pub channel: bool,
    pub leaf: Option<Id>,
    pub role: Option<RecoveryRoomRole>,
    pub scoped: Option<ScopedIdentityScope>,
    pub state: RecoveryCardState,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecoveryCatalogue {
    contacts: Limited<RecoveryContact, CONTACT_LIMIT>,
    rooms: Limited<RecoveryRoom, ROOM_LIMIT>,
    prepared_direct: Limited<PreparedDirect, CONTACT_LIMIT>,
    prepared_rooms: Limited<PreparedRoom, ROOM_LIMIT>,
}

impl RecoveryCatalogue {
    pub fn new(
        contacts: Vec<RecoveryContact>,
        rooms: Vec<RecoveryRoom>,
    ) -> Result<Self, StateError> {
        let value = Self {
            contacts: Limited::new(contacts).map_err(|_| invalid())?,
            rooms: Limited::new(rooms).map_err(|_| invalid())?,
            prepared_direct: Limited::default(),
            prepared_rooms: Limited::default(),
        };
        value.validate()?;
        Ok(value)
    }

    pub fn contacts(&self) -> &[RecoveryContact] {
        &self.contacts
    }

    pub fn rooms(&self) -> &[RecoveryRoom] {
        &self.rooms
    }

    pub fn prepared_direct(&self) -> &[PreparedDirect] {
        &self.prepared_direct
    }

    pub fn with_prepared_direct(
        mut self,
        mut rows: Vec<PreparedDirect>,
    ) -> Result<Self, StateError> {
        rows.sort_by_key(PreparedDirect::slot);
        self.prepared_direct = Limited::new(rows).map_err(|_| invalid())?;
        self.validate()?;
        Ok(self)
    }

    pub fn prepared_rooms(&self) -> &[PreparedRoom] {
        &self.prepared_rooms
    }

    pub fn with_prepared_rooms(mut self, mut rooms: Vec<PreparedRoom>) -> Result<Self, StateError> {
        rooms.sort_by_key(PreparedRoom::room);
        self.prepared_rooms = Limited::new(rooms).map_err(|_| invalid())?;
        self.validate()?;
        Ok(self)
    }

    pub(super) fn with_retained(&self, retained: &Self) -> Result<Self, StateError> {
        let mut contacts = self.contacts.to_vec();
        for saved in retained.contacts.iter() {
            if let Some(current) = contacts.iter().find(|row| row.slot == saved.slot) {
                let shared_card = saved.legacy == current.legacy && saved.legacy.is_some()
                    || saved.scoped == current.scoped && saved.scoped.is_some()
                    || saved.pending_scoped_card.is_some_and(|card| {
                        current.pending_scoped_card == Some(card)
                            || current.scoped.is_some_and(|address| address.card == card)
                    });
                if !shared_card {
                    return Err(invalid());
                }
            } else {
                contacts.push(saved.clone());
            }
        }
        contacts.sort_by_key(|row| row.slot);
        let mut rooms = self.rooms.to_vec();
        for saved in retained.rooms.iter() {
            if let Some(current) = rooms.iter().find(|row| row.room == saved.room) {
                if current.genesis_digest != saved.genesis_digest {
                    return Err(invalid());
                }
            } else {
                rooms.push(saved.clone());
            }
        }
        rooms.sort_by_key(|row| row.room);
        let mut prepared = self.prepared_direct.to_vec();
        prepared.extend(
            retained
                .prepared_direct
                .iter()
                .filter(|saved| {
                    !self
                        .contacts
                        .iter()
                        .any(|current| current.slot == saved.slot())
                })
                .cloned(),
        );
        let mut prepared_rooms = self.prepared_rooms.to_vec();
        prepared_rooms.extend(retained.prepared_rooms.iter()
            .filter(|saved| !self.rooms.iter().any(|room| room.room == saved.room()))
            .cloned());
        Self::new(contacts, rooms)?.with_prepared_direct(prepared)?.with_prepared_rooms(prepared_rooms)
    }

    pub(crate) fn validate(&self) -> Result<(), StateError> {
        let mut slots = BTreeSet::new();
        let mut wires = BTreeSet::new();
        let mut cards = BTreeMap::new();
        for contact in self.contacts.iter() {
            if usize::from(contact.slot) >= CONTACT_LIMIT
                || !slots.insert(contact.slot)
                || !label(&contact.label)
                || (contact.legacy.is_none()
                    && contact.scoped.is_none()
                    && contact.pending_scoped_card.is_none())
                || (contact.pending_scoped_card.is_some()
                    && (contact.legacy.is_some()
                        || contact.scoped.is_some()
                        || contact.state != RecoveryCardState::Pending))
            {
                return Err(invalid());
            }
            if let Some(card) = contact.pending_scoped_card
                && (card == [0; 32] || cards.insert(card, contact.slot).is_some())
            {
                return Err(invalid());
            }
            for address in [contact.legacy, contact.scoped].into_iter().flatten() {
                if address.card == [0; 32]
                    || cards
                        .insert(address.card, contact.slot)
                        .is_some_and(|earlier| earlier != contact.slot)
                    || address
                        .wire
                        .into_iter()
                        .any(|wire| wire == [0; 32] || !wires.insert(wire))
                {
                    return Err(invalid());
                }
            }
        }
        let mut ids = BTreeSet::new();
        for room in self.rooms.iter() {
            if [room.room, room.genesis_digest, room.head.id].contains(&[0; 32])
                || !ids.insert(room.room)
                || !label(&room.title)
                || room.leaf == Some([0; 32])
                || room.leaf.is_some() != room.role.is_some()
                || room.role.is_some_and(|role| {
                    room.channel
                        != matches!(role, RecoveryRoomRole::Publisher | RecoveryRoomRole::Reader)
                })
                || room.scoped.is_some_and(|scope| {
                    scope.id != room.room
                        || scope.incarnation == [0; 32]
                        || scope.purpose
                            != if room.channel {
                                ScopedPurpose::Channel
                            } else {
                                ScopedPurpose::Group
                            }
                })
            {
                return Err(invalid());
            }
        }
        if self
            .prepared_direct
            .windows(2)
            .any(|pair| pair[0].slot() >= pair[1].slot())
        {
            return Err(invalid());
        }
        let mut aliases = BTreeSet::new();
        for prepared in self.prepared_direct.iter() {
            let contact = self
                .contacts
                .iter()
                .find(|row| row.slot == prepared.slot())
                .ok_or_else(invalid)?;
            prepared.validate_card(contact)?;
            if !aliases.insert(prepared.anchor().initial.pair)
                || !aliases.insert(prepared.anchor().initial.scope.id)
            {
                return Err(invalid());
            }
        }
        if self.prepared_rooms.windows(2).any(|pair| pair[0].room() >= pair[1].room()) {
            return Err(invalid());
        }
        for prepared in self.prepared_rooms.iter() {
            let room = self.rooms.iter().find(|room| room.room == prepared.room()).ok_or_else(invalid)?;
            prepared.verify_catalogue(room)?;
        }
        Ok(())
    }
}

impl Drop for RecoveryCatalogue {
    fn drop(&mut self) {
        for contact in self.contacts.iter_mut() {
            contact.label.zeroize();
        }
        for room in self.rooms.iter_mut() {
            room.title.zeroize();
        }
    }
}

fn label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= LABEL_BYTES && !value.chars().any(char::is_control)
}

fn invalid() -> StateError {
    StateError::VaultRecoveryAuthenticationFailed
}
