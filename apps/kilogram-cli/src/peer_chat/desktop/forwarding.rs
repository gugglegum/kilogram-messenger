use super::*;
use kilogram_state::indexed_dialog::{forwarding::Source, reading::Target};
use serde::Deserialize;

pub enum ForwardAction {
    Status,
    Prepare {
        revision: u64,
        source: Source,
        to: Target,
    },
    Send {
        revision: u64,
        capture: String,
    },
    Cancel {
        revision: u64,
        capture: Option<String>,
    },
    Dismiss {
        revision: u64,
        capture: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardState {
    Empty,
    Preparing,
    Prepared,
    Expired,
    Accepted,
    Retiring,
    Failed,
}

#[derive(Deserialize)]
pub struct ForwardStatus {
    pub revision: u64,
    pub state: ForwardState,
    pub capture: Option<String>,
    pub request: Option<String>,
    pub event: Option<String>,
    pub source: Option<Source>,
    pub target: Option<Target>,
    pub content: Option<ForwardContent>,
    pub preview_version: Option<u8>,
    pub preparation_error: Option<String>,
    #[serde(default)]
    pub reply: bool,
    pub recipients: Option<Vec<GroupIdentity>>,
    #[serde(default)]
    pub destination_changed: bool,
    #[serde(default)]
    pub delivered: bool,
    #[serde(default)]
    pub cleanup_failed: bool,
}

#[derive(Deserialize)]
pub struct ForwardContent {
    pub text: Option<String>,
    pub name: Option<String>,
    pub size: Option<u64>,
}

pub struct ForwardResult {
    pub status: Option<ForwardStatus>,
    pub problem: Option<String>,
}

#[derive(Default)]
pub(super) struct ForwardPort {
    next: u64,
    active: Option<u64>,
    action: Option<ForwardAction>,
    result: Option<ForwardResult>,
}

impl AppHandle {
    pub fn forward_submit(&self, action: ForwardAction) -> Result<u64> {
        self.ui.check_open()?;
        let mut state = self
            .port
            .forwarding
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Проверяю пересылку"))?;
        ensure!(
            state.active.is_none(),
            "Предыдущая операция пересылки ещё выполняется"
        );
        let serial = state
            .next
            .checked_add(1)
            .context("Граница очереди пересылки")?;
        state.next = serial;
        state.active = Some(serial);
        state.action = Some(action);
        state.result = None;
        Ok(serial)
    }

    pub fn forward_result(&self, serial: u64) -> Option<ForwardResult> {
        let mut state = self.port.forwarding.try_lock().ok()?;
        if serial != state.next {
            return None;
        }
        state.result.take()
    }
}

impl Port {
    pub(in crate::peer_chat) fn forward_work(&self) -> Option<(u64, ForwardAction)> {
        let mut state = self.forwarding.lock().ok()?;
        Some((state.active?, state.action.take()?))
    }

    pub(in crate::peer_chat) fn forward_finish(&self, serial: u64, result: ForwardResult) {
        if let Ok(mut state) = self.forwarding.lock()
            && state.active == Some(serial)
        {
            state.result = Some(result);
            state.active = None;
            drop(state);
            (self.repaint)();
        }
    }
}
