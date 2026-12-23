use super::*;
use kilogram_first_dialog::composer::{GroupIntent, Stamp};
use kilogram_protocol::groups_v1::{Delivery, Head};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct GroupsView {
    pub supported: bool,
    #[serde(default)]
    pub channels: bool,
    #[serde(default)]
    pub scoped: bool,
    pub groups: Vec<GroupCard>,
    #[serde(default)]
    pub resources: serde_json::Value,
    #[serde(default)]
    pub page: Option<GroupPage>,
    #[serde(default)]
    pub notice: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GroupCard {
    pub id: String,
    pub title: String,
    pub head: Head,
    pub phase: GroupPhase,
    pub revision: u64,
    pub creator: GroupIdentity,
    pub is_creator: bool,
    #[serde(default)]
    pub scoped: bool,
    #[serde(default)]
    pub scoped_candidate: Option<String>,
    #[serde(default)]
    pub scoped_binding: Option<GroupScopedBinding>,
    #[serde(default)]
    pub channel_audience: Option<kilogram_protocol::channels_v1::Audience>,
    #[serde(default)]
    pub channel_expired: u32,
    #[serde(default)]
    pub recovery_gap: bool,
    #[serde(default)]
    pub channel_window_exhausted: bool,
    pub members: Vec<GroupMember>,
    pub invitation: Option<GroupInvitation>,
    pub waiting: usize,
    #[serde(default)]
    pub waiting_revisions: usize,
    #[serde(default)]
    pub unavailable_revisions: u64,
    pub can_archive: bool,
    #[serde(default)]
    pub files_ready: bool,
    #[serde(default)]
    pub imports: Vec<GroupImport>,
    #[serde(default)]
    pub exports: Vec<GroupExport>,
    #[serde(default)]
    pub file_import_notice: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum GroupPhase {
    Invited,
    Joining,
    Active,
    Left,
    Removed,
    Closed,
    Conflict,
    Retiring,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GroupIdentity {
    pub account: String,
    pub device: String,
    pub certificate: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GroupScopedBinding {
    pub request: String,
    pub relationship: String,
    pub member: GroupIdentity,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GroupMember {
    pub id: String,
    pub peer: GroupIdentity,
    pub local: bool,
    pub route: GroupRoute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum GroupRoute {
    ChannelRoster,
    Local,
    Ready,
    Waiting,
    Unsupported,
    MissingContact,
    ChainUnavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GroupInvitation {
    pub id: String,
    pub target: GroupIdentity,
    pub audience: Vec<GroupIdentity>,
    pub ready: usize,
    pub expires: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GroupPage {
    pub id: String,
    pub head: Head,
    pub revision: u64,
    pub rows: Vec<GroupRow>,
    pub older: Option<String>,
    #[serde(default)]
    pub newer: Option<kilogram_state::indexed_dialog::groups::Position>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GroupRow {
    pub id: String,
    pub head: Head,
    pub author: String,
    #[serde(default)]
    pub origin: kilogram_state::indexed_dialog::groups::HistoryOrigin,
    #[serde(default)]
    pub reading_point: Option<kilogram_state::indexed_dialog::reading::Point>,
    pub height: u32,
    pub waiting: bool,
    pub text: String,
    pub request: String,
    pub delivery: Vec<GroupDelivery>,
    #[serde(default)]
    pub file: Option<GroupFile>,
    #[serde(default)]
    pub version: Option<MessageVersion>,
    #[serde(default)]
    pub edit: Option<kilogram_first_dialog::composer::EditTarget>,
    #[serde(default)]
    pub reply: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GroupFile {
    pub name: String,
    pub size: u64,
    pub status: String,
    pub can_download: bool,
    pub downloaded: u64,
    pub object: Option<String>,
    pub revision: Option<u64>,
    #[serde(default)]
    pub attachment: Option<String>,
    pub verified: Vec<GroupIdentity>,
    #[serde(default)]
    pub verification_reported: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GroupImport {
    pub object: String,
    pub revision: u64,
    pub name: Option<String>,
    pub size: u64,
    pub original: Option<String>,
    pub origin: Head,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GroupExport {
    pub id: String,
    pub destination: String,
    pub result: serde_json::Value,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub can_check: bool,
    #[serde(default)]
    pub can_discard: bool,
    pub temporary_name: Option<String>,
    pub os_error: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct GroupDelivery {
    pub peer: GroupIdentity,
    pub state: Delivery,
    pub wire: Option<String>,
}

#[derive(Clone)]
pub struct PresentedGroup {
    pub(super) scope: Arc<()>,
    generation: u64,
    pub card: GroupCard,
}
impl PresentedGroup {
    pub(in crate::peer_chat) fn selection(&self) -> u64 {
        self.generation
    }
}

pub enum GroupAction {
    Invite(ChoiceRef),
    Join { accept: bool },
    AcceptScopedCandidate(String),
    ProposeScopedBinding { member: String, target: ChoiceRef },
    ConfirmScopedBinding(String),
    Send(Stamp),
    CheckSend,
    ResumeSend,
    KeepDraft,
    Leave,
    Remove(String),
    Archive,
    Attachment,
    File(GroupFileAction),
    Older(String),
    Latest,
}

pub enum GroupFileAction {
    Import(std::path::PathBuf),
    Forward { object: String, revision: u64, target: String, head: Head },
    ForwardPersonal { object: String, revision: u64, target: ChoiceRef, consent: String },
    Send { object: String, revision: u64, request: [u8; 16], origin: Head },
    Reconcile { object: String, revision: u64, request: [u8; 16], origin: Head, cancel: bool },
    Download { event: String, revision: Option<u64>, paused: bool },
    Retire { object: String, revision: u64 },
    Export { event: String, object: String, revision: u64, id: String, path: std::path::PathBuf, conflict: Option<String> },
    ExportAcknowledge { id: String, manual: bool },
    ExportCheck { id: String, discard: bool },
    ExportCancel { id: String },
}

#[cfg(test)]
#[test]
fn closed_channel_personal_forward_rejects_stale_displayed_target() -> Result<()> {
    let port = Port::fixture();
    let selections = decision::selection::Selection::default();
    let binding = decision::selection::Binding {
        account: [1; 32],
        incarnation: [2; 32],
        context: kilogram_state::indexed_dialog::contacts::ContextRef {
            relationship: [3; 32],
            context: [4; 32],
        },
        peer_account: [5; 32],
        peer_device: [6; 32],
        peer_certificate: [7; 32],
    };
    let choices = std::collections::BTreeMap::from([("Личный чат".to_owned(), binding)]);
    let listed = || -> Result<ChoiceRef> {
        Ok(ChoiceRef {
            scope: port.scope.clone(),
            choice: selections.listed().pop().context("Display choice")?,
        })
    };
    selections.choices(choices.clone())?;
    let old = listed()?;
    let old_consent = "old";
    port.update(|state| state.view.contacts.push(ContactView {
        reference: ContactRef { scope: port.scope.clone(), relationship: old.relationship_key() },
        cancel: None,
        relationship: old.relationship_key(),
        label: "Подписчик".into(),
        peer_account: None,
        active: true,
        approved: true,
        needs_decision: false,
        setup: ContactSetup::LocalReady,
        conversations: vec![ConversationView {
            scoped: false,
            previous: false,
            waiting_revisions: 0,
            unavailable_revisions: 0,
            choice: old.clone(),
            installed: true,
            history_ready: true,
            history_segment: 0,
            queue_ready: true,
            has_history: false,
            permission_current: true,
            permission_expires: None,
            permission_id: Some(old_consent.into()),
            connected: false,
            route: None,
            observed_at: None,
        }],
    }));
    port.check_personal_forward(&old, old_consent)?;
    selections.choices(Default::default())?;
    selections.choices(choices)?;
    let current = listed()?;
    assert_eq!(current.key(), old.key());
    assert_ne!(current.generation(), old.generation());
    port.update(|state| state.view.contacts[0].conversations[0].choice = current.clone());
    assert!(port.check_personal_forward(&old, old_consent).is_err());
    port.check_personal_forward(&current, old_consent)?;
    port.update(|state| state.view.contacts[0].conversations[0].permission_id = Some("new".into()));
    assert!(port.check_personal_forward(&current, old_consent).is_err());
    port.check_personal_forward(&current, "new")
}

pub(in crate::peer_chat) enum GroupCommand {
    Create {
        generation: u64,
        title: String,
        request: [u8; 16],
        channel: bool,
        scoped: bool,
    },
    Selected(PresentedGroup, GroupAction),
    Send(PresentedGroup, GroupIntent),
}

#[derive(Clone)]
pub(in crate::peer_chat) struct GroupEdit {
    pub stamp: Stamp,
    pub text: Zeroizing<String>,
    pub reply: Option<kilogram_protocol::replies_v1::CapturedTarget>,
}

#[derive(Default)]
pub(super) struct GroupPort {
    generation: u64,
    selected: Option<String>,
    view: GroupsView,
    pending: Option<GroupCommand>,
    busy: bool,
    edits: BTreeMap<String, GroupEdit>,
    latest: BTreeMap<String, GroupEdit>,
}

impl GroupPort {
    pub(super) fn reading_ids(&self) -> impl Iterator<Item = &str> {
        self.view.groups.iter().map(|card| card.id.as_str())
    }

    fn select(&mut self, id: Option<String>) -> Result<()> {
        self.generation = self
            .generation
            .checked_add(1)
            .context("Граница выбора группы")?;
        self.selected = id;
        self.view.notice = None;
        self.view.page = None;
        Ok(())
    }

    pub(super) fn current(&self, shown: &PresentedGroup) -> bool {
        self.selected.as_ref() == Some(&shown.card.id)
            && self.generation == shown.generation
            && self.view.groups.iter().any(|card| {
                card.id == shown.card.id
                    && card.head == shown.card.head
                    && card.phase == shown.card.phase
                    && card.invitation.as_ref().map(|offer| &offer.id)
                        == shown.card.invitation.as_ref().map(|offer| &offer.id)
            })
    }

    fn enqueue(&mut self, command: GroupCommand) -> Result<()> {
        ensure!(
            self.pending.is_none() && !self.busy,
            "Подождите завершения действия в группе"
        );
        self.pending = Some(command);
        self.view.notice = None;
        Ok(())
    }
}

impl AppHandle {
    pub fn groups(&self) -> Option<GroupsView> {
        self.port
            .groups
            .try_lock()
            .ok()
            .map(|state| state.view.clone())
    }

    pub fn choose_group(&self, id: &str) -> Result<()> {
        self.show_unbound()?;
        let mut state = self
            .port
            .groups
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Группы обновляются"))?;
        ensure!(
            state.view.groups.iter().any(|card| card.id == id),
            "Группа изменилась"
        );
        state.select(Some(id.to_owned()))?;
        drop(state);
        (self.port.repaint)();
        Ok(())
    }

    pub fn present_group(&self, id: &str, frame: u64) -> Result<PresentedGroup> {
        self.frame(frame)?;
        let state = self
            .port
            .groups
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Группы обновляются"))?;
        ensure!(state.selected.as_deref() == Some(id), "Выберите группу");
        let card = state
            .view
            .groups
            .iter()
            .find(|card| card.id == id)
            .context("Группа изменилась")?;
        Ok(PresentedGroup {
            scope: self.port.scope.clone(),
            generation: state.generation,
            card: card.clone(),
        })
    }

    pub fn create_group(&self, title: String) -> Result<()> {
        self.create_group_or_channel(title, false, false)
    }

    pub fn create_channel(&self, title: String) -> Result<()> {
        self.create_group_or_channel(title, true, false)
    }

    pub fn create_scoped_room(&self, title: String, channel: bool) -> Result<()> {
        self.create_group_or_channel(title, channel, true)
    }

    fn create_group_or_channel(&self, title: String, channel: bool, scoped: bool) -> Result<()> {
        let mut request = [0; 16];
        getrandom::fill(&mut request)
            .map_err(|_| anyhow::anyhow!("Идентификатор группы недоступен"))?;
        let mut state = self
            .port
            .groups
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Группы обновляются"))?;
        ensure!(state.view.supported && (!channel || state.view.channels) && (!scoped || state.view.scoped),
            "Группа или канал недоступны");
        let generation = state.generation;
        state.enqueue(GroupCommand::Create {
            generation,
            title,
            request,
            channel,
            scoped,
        })
    }

    pub fn group_action(&self, shown: &PresentedGroup, action: GroupAction) -> Result<()> {
        self.scope(&shown.scope)?;
        let draft = if matches!(action, GroupAction::Send(_)) {
            self.group_composer_snapshot()?
                .groups
                .into_iter()
                .find(|slot| slot.group == shown.card.id)
        } else {
            None
        };
        if let GroupAction::Invite(choice) | GroupAction::ProposeScopedBinding { target: choice, .. } = &action {
            self.scope(&choice.scope)?;
            let state = self
                .port
                .state
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Собеседники обновляются"))?;
            ensure!(
                state.view.contacts.iter().any(|contact| contact
                    .conversations
                    .iter()
                    .find(|current| current.scoped == shown.card.scoped && (!current.scoped || !current.previous))
                    .is_some_and(|current| current.choice.key() == choice.key()
                        && current.choice.generation() == choice.generation())),
                "Собеседник изменился"
            );
        }
        if let GroupAction::File(GroupFileAction::ForwardPersonal { target, consent, .. }) = &action {
            self.port.check_personal_forward(target, consent)?;
        }
        let mut state = self
            .port
            .groups
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Группы обновляются"))?;
        ensure!(
            state.current(shown),
            "Группа изменилась. Проверьте текущий состав"
        );
        if let GroupAction::Send(stamp) = action {
            ensure!(shown.card.channel_audience.is_none() || shown.card.is_creator,
                "Публиковать может только издатель");
            let local = state.latest.get(&shown.card.id).filter(|edit| {
                draft.as_ref().is_none_or(|slot| {
                    slot.stamp.slot == edit.stamp.slot && slot.stamp.revision < edit.stamp.revision
                })
            });
            let (current, text, reply) = if let Some(edit) = local {
                (edit.stamp, edit.text.as_str(), edit.reply)
            } else {
                let slot = draft.as_ref().context("Групповой черновик недоступен")?;
                (slot.stamp, slot.text.as_str(), slot.reply)
            };
            ensure!(
                stamp == current && !text.trim().is_empty(),
                "Показанный черновик изменился"
            );
            if let Some(reply) = reply {
                ensure!(text.len() <= kilogram_protocol::replies_v1::MAX_TEXT, "Ответ больше3840 байт");
                reply.reference().check()?;
            }
            let mut request = [0; 16];
            getrandom::fill(&mut request)
                .map_err(|_| anyhow::anyhow!("Идентификатор отправки недоступен"))?;
            ensure!(request != [0; 16], "Идентификатор отправки недоступен");
            let intent = GroupIntent {
                stamp,
                head: shown.card.head,
                channel_audience: shown.card.channel_audience,
                request,
                text: text.to_owned(),
                reply,
            };
            state.enqueue(GroupCommand::Send(shown.clone(), intent))
        } else {
            state.enqueue(GroupCommand::Selected(shown.clone(), action))
        }
    }

    fn group_composer_snapshot(&self) -> Result<kilogram_first_dialog::composer::Snapshot> {
        self.port
            .state
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Черновики обновляются"))?
            .view
            .composers
            .clone()
            .filter(|snapshot| snapshot.available)
            .context("Групповые черновики недоступны")
    }

    pub fn save_group_draft(
        &self,
        shown: &PresentedGroup,
        text: Zeroizing<String>,
    ) -> Result<Stamp> {
        self.save_group_draft_value(shown, text, None)
    }

    pub fn save_group_draft_value(&self, shown: &PresentedGroup, text: Zeroizing<String>,
        reply: Option<kilogram_protocol::replies_v1::CapturedTarget>) -> Result<Stamp> {
        self.scope(&shown.scope)?;
        ensure!(
            text.len() <= kilogram_protocol::groups_v1::MAX_TEXT,
            "Сообщение слишком длинное"
        );
        let snapshot = self.group_composer_snapshot()?;
        let store = snapshot
            .slot(kilogram_first_dialog::composer::UNBOUND)
            .context("Групповые черновики недоступны")?
            .stamp
            .store;
        let persisted = snapshot
            .groups
            .iter()
            .find(|slot| slot.group == shown.card.id)
            .map(|slot| slot.stamp);
        let mut state = self
            .port
            .groups
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Группы обновляются"))?;
        ensure!(
            state.current(shown) && shown.card.phase == GroupPhase::Active,
            "Показанная группа изменилась"
        );
        let id = &shown.card.id;
        let local = state.latest.get(id).map(|edit| edit.stamp);
        let mut stamp = match (persisted, local) {
            (Some(persisted), Some(local))
                if persisted.slot == local.slot && local.revision > persisted.revision =>
            {
                local
            }
            (Some(persisted), _) => persisted,
            (None, Some(local)) => local,
            (None, None) => {
                let mut slot = [0; 16];
                getrandom::fill(&mut slot)
                    .map_err(|_| anyhow::anyhow!("Идентификатор черновика недоступен"))?;
                ensure!(slot != [0; 16], "Идентификатор черновика недоступен");
                Stamp {
                    store,
                    slot,
                    revision: 0,
                }
            }
        };
        // A receipt can clear the selected revision while a later edit is
        // waiting for IO. Reserve a revision for that clear between edits.
        stamp.revision = stamp
            .revision
            .checked_add(2)
            .context("Граница версий черновика")?;
        let edit = GroupEdit { stamp, text, reply };
        state.latest.insert(id.clone(), edit.clone());
        state.edits.insert(id.clone(), edit);
        Ok(stamp)
    }
}

impl Port {
    pub(super) fn clear_group_selection(&self) -> Result<()> {
        self.groups
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Группы обновляются"))?
            .select(None)
    }

    pub(in crate::peer_chat) fn group_work(
        &self,
    ) -> (BTreeMap<String, GroupEdit>, Option<GroupCommand>) {
        let Ok(mut state) = self.groups.lock() else {
            return Default::default();
        };
        let command = state.pending.take().filter(|command| match command {
            GroupCommand::Create { generation, .. } => state.generation == *generation,
            GroupCommand::Selected(shown, _) | GroupCommand::Send(shown, _) => state.current(shown),
        });
        if command.is_some() {
            state.busy = true;
        }
        (std::mem::take(&mut state.edits), command)
    }

    pub(in crate::peer_chat) fn group_selection(&self) -> Option<(u64, String, Option<GroupPage>)> {
        let state = self.groups.lock().ok()?;
        Some((
            state.generation,
            state.selected.clone()?,
            state.view.page.clone(),
        ))
    }

    pub(in crate::peer_chat) fn group_authorized(&self, shown: &PresentedGroup) -> bool {
        Arc::ptr_eq(&self.scope, &shown.scope)
            && self.groups.lock().is_ok_and(|state| state.current(shown))
    }

    pub(in crate::peer_chat) fn check_personal_forward(&self, target: &ChoiceRef, consent: &str) -> Result<()> {
        ensure!(Arc::ptr_eq(&self.scope, &target.scope), "Личный чат другого профиля");
        let state = self.state.try_lock().map_err(|_| anyhow::anyhow!("Собеседники обновляются"))?;
        ensure!(state.view.contacts.iter().flat_map(|contact| &contact.conversations).any(|current| {
            current.choice.choice.binding == target.choice.binding
                && current.choice.generation() == target.generation()
                && current.queue_ready && current.permission_is_current()
                && current.permission_id.as_deref() == Some(consent)
        }), "Выбранный личный чат или его разрешение изменились");
        Ok(())
    }

    pub(in crate::peer_chat) fn group_report(&self, generation: u64, notice: Option<String>) {
        if let Ok(mut state) = self.groups.lock() {
            state.busy = false;
            if generation == state.generation {
                state.view.notice = notice;
            }
        }
        (self.repaint)();
    }

    pub(in crate::peer_chat) fn group_draft_problem(&self, id: &str, notice: String) {
        if let Ok(mut state) = self.groups.lock()
            && state.selected.as_deref() == Some(id)
        {
            state.view.notice = Some(notice);
        }
        (self.repaint)();
    }

    pub(in crate::peer_chat) fn group_refresh(
        &self,
        catalog: Option<GroupsView>,
        page: Option<(u64, GroupPage)>,
    ) {
        let mut changed = false;
        if let Ok(mut state) = self.groups.lock() {
            if let Some(catalog) = catalog {
                changed = state.view.supported != catalog.supported
                    || state.view.channels != catalog.channels
                    || state.view.groups != catalog.groups;
                state.view.supported = catalog.supported;
                state.view.channels = catalog.channels;
                state.view.scoped = catalog.scoped;
                state.view.groups = catalog.groups;
                state.view.resources = catalog.resources;
                let active: Vec<_> = state
                    .view
                    .groups
                    .iter()
                    .filter(|card| card.phase == GroupPhase::Active)
                    .map(|card| card.id.clone())
                    .collect();
                state.latest.retain(|id, _| active.contains(id));
                if state
                    .selected
                    .as_ref()
                    .is_some_and(|id| !state.view.groups.iter().any(|card| &card.id == id))
                {
                    state.selected = None;
                    state.view.page = None;
                }
            }
            if let Some((generation, page)) = page
                && state.generation == generation
                && state.selected.as_ref() == Some(&page.id)
                && state.view.page.as_ref() != Some(&page)
            {
                state.view.page = Some(page);
                changed = true;
            }
        }
        if changed {
            (self.repaint)();
        }
    }
}
