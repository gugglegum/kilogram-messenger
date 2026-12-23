//! Key-free local view of the catalogue retained from a recovery publication.
use kilogram_state::{RecoveryCardState, RecoveryCatalogue, RecoveryRoomRole};
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryPreview {
    pub contacts: Vec<RecoveryPreviewEntry>,
    pub rooms: Vec<RecoveryPreviewEntry>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryPreviewEntry {
    pub label: String,
    pub status: String,
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<u8>,
}

impl RecoveryPreview {
    pub(crate) fn from_catalogue(catalogue: &RecoveryCatalogue) -> Self {
        let status = |state| match state {
            RecoveryCardState::Active => "Ранее действовала, ждёт проверки",
            RecoveryCardState::Pending => "Ожидала подтверждения",
            RecoveryCardState::Removed => "Удалена",
            RecoveryCardState::Blocked => "Заблокирована",
            RecoveryCardState::Left => "Участие завершено",
            RecoveryCardState::Closed => "Закрыта",
            RecoveryCardState::Unavailable => "Текущая доступность неизвестна",
        };
        let contacts = catalogue.contacts().iter().map(|contact| RecoveryPreviewEntry {
            label: contact.label.clone(),
            status: if catalogue.prepared_direct().iter().any(|ready| ready.slot() == contact.slot) {
                "Подготовлена обеими сторонами, ждёт проверки связи"
            } else {
                status(contact.state)
            }.into(),
            kind: None,
            slot: Some(contact.slot),
        }).collect();
        let rooms = catalogue.rooms().iter().map(|room| RecoveryPreviewEntry {
            label: room.title.clone(),
            status: status(room.state).into(),
            slot: None,
            kind: Some(match room.role {
                Some(RecoveryRoomRole::Creator) => "Группа, создатель",
                Some(RecoveryRoomRole::Member) => "Группа, участник",
                Some(RecoveryRoomRole::Publisher) => "Канал, издатель",
                Some(RecoveryRoomRole::Reader) => "Канал, читатель",
                None if room.channel => "Канал",
                None => "Группа",
            }.into()),
        }).collect();
        Self { contacts, rooms }
    }
}
