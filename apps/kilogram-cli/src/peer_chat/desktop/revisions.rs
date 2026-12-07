use super::*;
use kilogram_first_dialog::composer::{EditAddress, EditSlot, EditTarget, Stamp};
use kilogram_protocol::revisions_v1::Operation;
use serde::Deserialize;
use std::collections::VecDeque;

#[derive(Clone)]
pub enum RevisionSelection {
    Direct(PresentedTarget),
    Group(PresentedGroup),
}

impl RevisionSelection {
    pub fn forwarding_target(&self) -> Result<kilogram_state::indexed_dialog::reading::Target> {
        use kilogram_state::indexed_dialog::reading::Target;
        Ok(match self {
            Self::Direct(target) => {
                let context = &target.offer.target.binding.context;
                Target::Direct(kilogram_state::indexed_dialog::contacts::ContextRef {
                    relationship: context.relationship, context: context.context,
                })
            }
            Self::Group(group) => Target::Room(crate::ordered_dialog::state::parse_id(&group.card.id)?),
        })
    }

    pub fn address(&self) -> EditAddress {
        match self {
            Self::Direct(target) => {
                EditAddress::Direct(target.offer.target.binding.draft_binding())
            }
            Self::Group(group) => EditAddress::Group {
                id: group.card.id.clone(),
                head: group.card.head,
            },
        }
    }

    pub fn matches(&self, address: &EditAddress) -> bool {
        match (self.address(), address) {
            (EditAddress::Direct(current), EditAddress::Direct(saved)) => current == *saved,
            (EditAddress::Group { id, .. }, EditAddress::Group { id: saved, .. }) => id == *saved,
            _ => false,
        }
    }

    pub fn same_presentation(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Direct(a), Self::Direct(b)) => Arc::ptr_eq(&a.offer.scope, &b.offer.scope)
                && a.offer.target == b.offer.target,
            (Self::Group(a), Self::Group(b)) => a.selection() == b.selection()
                && a.card.id == b.card.id && a.card.head == b.card.head,
            _ => false,
        }
    }
}

pub enum RevisionAction {
    Begin {
        target: EditTarget,
        text: Zeroizing<String>,
    },
    Continue { expected: EditSlot, target: EditTarget },
    Save {
        key: String,
        stamp: Stamp,
        text: Zeroizing<String>,
    },
    Submit {
        slot: EditSlot,
        operation: Operation,
    },
    Inspect(EditSlot),
    Retry(EditSlot),
    Close {
        key: String,
        stamp: Stamp,
    },
    History {
        event: String,
        offset: usize,
        cursor: Option<String>,
    },
}

pub(in crate::peer_chat) struct RevisionCommand {
    pub selected: RevisionSelection,
    pub action: RevisionAction,
}

#[derive(Clone, Deserialize)]
pub struct VersionPage {
    pub original: String,
    pub versions: Vec<MessageVersion>,
    pub next: Option<usize>,
    pub cursor: Option<String>,
    pub conflict: Option<serde_json::Value>,
}

#[derive(Default)]
pub(super) struct RevisionPort {
    pending: VecDeque<RevisionCommand>,
    report: Option<(EditAddress, Option<String>, Option<VersionPage>)>,
}

impl AppHandle {
    pub fn revise(&self, selected: &RevisionSelection, action: RevisionAction) -> Result<()> {
        self.ui.check_open()?;
        ensure!(
            self.port.revision_authorized(&self.ui, selected),
            "Показанная переписка изменилась"
        );
        let mut state = self
            .port
            .revisions
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Редактор занят"))?;
        let command = RevisionCommand {
            selected: selected.clone(),
            action,
        };
        if let RevisionAction::Save { key, stamp, .. } = &command.action
            && let Some(previous) = state.pending.back_mut()
            && previous.selected.address() == selected.address()
            && let RevisionAction::Save {
                key: old,
                stamp: prior,
                ..
            } = &previous.action
            && old == key
            && prior.slot == stamp.slot
            && prior.revision < stamp.revision
        {
            *previous = command;
        } else {
            ensure!(state.pending.len() < 16, "Очередь редактора заполнена");
            state.pending.push_back(command);
        }
        Ok(())
    }

    pub fn take_revision_report(
        &self,
        selected: &RevisionSelection,
    ) -> Option<(Option<String>, Option<VersionPage>)> {
        let mut state = self.port.revisions.try_lock().ok()?;
        if state
            .report
            .as_ref()
            .is_some_and(|(address, _, _)| selected.matches(address))
        {
            state.report.take().map(|(_, notice, page)| (notice, page))
        } else {
            None
        }
    }
}

impl Port {
    pub(in crate::peer_chat) fn revision_authorized(
        &self,
        ui: &Ui,
        selected: &RevisionSelection,
    ) -> bool {
        match selected {
            RevisionSelection::Direct(target) => {
                Arc::ptr_eq(&self.scope, &target.offer.scope)
                    && target.frame > 0
                    && ui.prompts.selection.is_current(&target.offer.target)
            }
            RevisionSelection::Group(shown) => self.group_authorized(shown),
        }
    }

    pub(in crate::peer_chat) fn revision_work(&self) -> Option<RevisionCommand> {
        self.revisions.lock().ok()?.pending.pop_front()
    }

    pub(in crate::peer_chat) fn revision_report(
        &self,
        selected: &RevisionSelection,
        result: Result<Option<VersionPage>>,
    ) {
        if let Ok(mut state) = self.revisions.lock() {
            let (notice, page) = match result {
                Ok(None) => return,
                Ok(Some(page)) => (None, Some(page)),
                Err(error) => (Some(format!("{error:#}")), None),
            };
            state.report = Some((selected.address(), notice, page));
        }
        (self.repaint)();
    }
}
