//! Reconcile one protected intent with the durable local runtime queue.
use super::send_intent::{Intent, IntentBackend, Phase, Store, valid_text};
use crate::operation::OperationControl;
use kilogram_runtime_ipc::ordered2::{Delivery2, MessageError2, RequestStatus2, SendReceipt2};
use serde::Serialize;
use std::sync::Arc;
use zeroize::Zeroizing;

pub type IpcResult<T> = Result<T, MessageError2>;

pub(super) enum OriginalStatus {
    UnknownRequest,
    Accepted(RequestStatus2),
    Terminal,
}

pub(super) trait SendRuntime {
    fn operation(&self) -> Option<&OperationControl> {
        None
    }
    fn check_send(&mut self, slot: u8) -> IpcResult<()>;
    fn check_new_send(&mut self, slot: u8, request: [u8; 16]) -> Result<(), &'static str> {
        check_new_request(self, slot, request)
    }
    fn lookup(&mut self, slot: u8, request: [u8; 16]) -> IpcResult<Option<RequestStatus2>>;
    fn send(&mut self, slot: u8, request: [u8; 16], text: &str) -> IpcResult<SendReceipt2>;
    fn lookup_original(&mut self, intent: &Intent) -> IpcResult<OriginalStatus> {
        Ok(self.lookup(intent.slot, intent.request)?.map_or(OriginalStatus::UnknownRequest, OriginalStatus::Accepted))
    }
    fn send_original(&mut self, intent: &Intent) -> IpcResult<SendReceipt2> {
        self.send(intent.slot, intent.request, &intent.text)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Empty,
    DraftRejected,
    Unconfirmed,
    RetryAvailable,
    Queued,
    Materialized,
    Delivered,
    Conflict,
    StorageBlocked,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Submission {
    Protected,
    Retained,
}

#[derive(PartialEq, Eq)]
pub enum RequestOperation {
    Send(Zeroizing<String>),
    Status,
    Retry,
}

impl std::fmt::Debug for RequestOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Send(_) => "Send",
            Self::Status => "Status",
            Self::Retry => "Retry",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    Unknown,
    Unconfirmed,
    RetryAvailable,
    Queued,
    Materialized,
    Delivered,
    Refused,
}

#[derive(Clone, Debug, Serialize)]
pub struct RequestReport {
    pub state: RequestState,
    pub protected: Option<bool>,
    pub event_id: Option<String>,
    #[serde(skip_serializing_if = "false_flag")]
    pub draft_clear_pending: bool,
}
fn false_flag(value: &bool) -> bool {
    !*value
}

impl RequestReport {
    pub(super) fn from_status(status: Option<RequestStatus2>) -> Self {
        let state = match status.map(|value| value.delivery) {
            None => RequestState::Unknown,
            Some(Delivery2::Queued) => RequestState::Queued,
            Some(Delivery2::Materialized) => RequestState::Materialized,
            Some(Delivery2::Delivered) => RequestState::Delivered,
        };
        Self {
            state,
            protected: None,
            event_id: status
                .and_then(|value| value.receipt.event)
                .map(|event| super::artifact::hex(&event)),
            draft_clear_pending: false,
        }
    }
}

pub type RequestResult = Result<RequestReport, &'static str>;

pub struct Submitted {
    pub slot: u8,
    pub context: [u8; 32],
    pub request: [u8; 16],
    pub text: Zeroizing<String>,
    pub capture: Option<crate::composer::Capture>,
}

#[derive(Clone)]
pub struct Projection {
    pub busy: bool,
    pub progress: Progress,
    pub item: Option<Arc<Submitted>>,
    pub event: Option<[u8; 32]>,
    pub draft_clear_pending: bool,
}
impl Projection {
    pub fn has_unsettled_original(&self) -> bool {
        self.busy || self.item.is_some() && self.event.is_none()
            || matches!(self.progress, Progress::Conflict | Progress::StorageBlocked)
    }
}
impl Default for Projection {
    fn default() -> Self {
        Self {
            busy: true,
            progress: Progress::Empty,
            item: None,
            event: None,
            draft_clear_pending: false,
        }
    }
}
impl Progress {
    pub fn notice(self) -> Option<&'static str> {
        match self {
            Self::Empty => None,
            Self::DraftRejected => Some("The new draft was not submitted."),
            Self::Unconfirmed => Some("The saved send is awaiting confirmation."),
            Self::RetryAvailable => Some("The saved send was not found in the local runtime."),
            Self::Queued => Some("The saved send is in the local queue."),
            Self::Materialized => Some("The saved send is in history; delivery is not confirmed."),
            Self::Delivered => Some("The saved send was delivered."),
            Self::Conflict => Some("The saved send is blocked and needs inspection."),
            Self::StorageBlocked => Some("The protected send record could not be used or updated."),
        }
    }
}

pub(super) struct Recovery {
    store: anyhow::Result<IntentBackend>,
    conflict: bool,
    known: Option<([u8; 16], SendReceipt2)>,
    pub(super) progress: Progress,
    busy: bool,
    protected: bool,
    item: Option<Arc<Submitted>>,
    event: Option<[u8; 32]>,
}
impl Recovery {
    pub(super) fn new(store: anyhow::Result<Store>) -> Self {
        Self::backend(store.map(IntentBackend::Legacy))
    }
    pub(crate) fn account(store: anyhow::Result<crate::composer::AccountIntentView>) -> Self {
        Self::backend(store.map(IntentBackend::Account))
    }
    fn backend(store: anyhow::Result<IntentBackend>) -> Self {
        Self {
            progress: if store.is_ok() {
                Progress::Empty
            } else {
                Progress::StorageBlocked
            },
            store,
            conflict: false,
            known: None,
            busy: true,
            protected: false,
            item: None,
            event: None,
        }
    }

    pub(super) fn projection(&self) -> Projection {
        let draft_clear_pending = self.clear_pending() || self.reply_waiting_for_event();
        let progress = if draft_clear_pending {
            if self
                .known
                .is_some_and(|(_, receipt)| receipt.event.is_some())
            {
                Progress::Materialized
            } else {
                Progress::Queued
            }
        } else {
            self.progress
        };
        Projection {
            busy: self.busy,
            progress,
            item: self.item.clone(),
            event: self.event,
            draft_clear_pending,
        }
    }

    fn remember(&mut self, intent: &Intent) {
        self.busy = true;
        self.protected = true;
        if !self.item.as_ref().is_some_and(|item| {
            item.slot == intent.slot
                && item.context == intent.context
                && item.request == intent.request
                && item.text.as_str() == intent.text
                && item.capture == intent.capture
        }) {
            self.event = None;
            self.item = Some(Arc::new(Submitted {
                slot: intent.slot,
                context: intent.context,
                request: intent.request,
                text: Zeroizing::new(intent.text.clone()),
                capture: intent.capture.clone(),
            }));
        }
    }

    fn pending(&mut self) -> Result<Option<Intent>, &'static str> {
        let pending = self.store.as_ref().ok().and_then(|store| store.load().ok());
        let expected = self.item.as_ref().filter(|_| self.protected);
        match pending {
            Some(intent)
                if expected.is_none_or(|item| {
                    intent.as_ref().is_some_and(|saved| {
                        saved.slot == item.slot
                            && saved.context == item.context
                            && saved.request == item.request
                            && saved.text == item.text.as_str()
                            && saved.capture == item.capture
                    })
                }) =>
            {
                Ok(intent)
            }
            _ => {
                self.busy = true;
                self.progress = Progress::StorageBlocked;
                Err("storage_blocked")
            }
        }
    }

    pub(super) fn submit(
        &mut self,
        runtime: &mut impl SendRuntime,
        slot: u8,
        text: Zeroizing<String>,
    ) -> Submission {
        if self.conflict {
            return Submission::Retained;
        }
        match self.pending() {
            Ok(None) => self.busy = false,
            Ok(Some(intent)) => {
                self.remember(&intent);
                return Submission::Retained;
            }
            Err(_) => return Submission::Retained,
        }
        if !valid_text(&text)
            || !self
                .store
                .as_ref()
                .is_ok_and(|store| store.context(slot).is_ok())
            || runtime.check_send(slot).is_err()
        {
            self.progress = Progress::DraftRejected;
            return Submission::Retained;
        }
        let mut request = [0; 16];
        if getrandom::fill(&mut request).is_err()
            || !matches!(runtime.lookup(slot, request), Ok(None))
        {
            self.progress = Progress::DraftRejected;
            return Submission::Retained;
        }
        self.prepare_and_dispatch(runtime, slot, request, text, None)
    }

    fn prepare_and_dispatch(
        &mut self,
        runtime: &mut impl SendRuntime,
        slot: u8,
        request: [u8; 16],
        text: Zeroizing<String>,
        capture: Option<crate::composer::Capture>,
    ) -> Submission {
        if runtime.operation().is_some_and(|op| !op.begin_prepare()) {
            return Submission::Retained;
        }
        match self
            .store
            .as_ref()
            .ok()
            .and_then(|store| store.prepare(slot, request, text, capture).ok())
        {
            Some(intent) => {
                self.remember(&intent);
                if let Some(op) = runtime.operation() {
                    op.protected();
                }
                self.dispatch(runtime, intent);
                Submission::Protected
            }
            None => {
                self.busy = true;
                self.progress = Progress::StorageBlocked;
                Submission::Retained
            }
        }
    }

    pub(super) fn request(
        &mut self,
        runtime: &mut impl SendRuntime,
        slot: u8,
        request: [u8; 16],
        operation: RequestOperation,
    ) -> RequestResult {
        self.request_captured(runtime, slot, request, operation, None)
    }
    pub(crate) fn request_captured(
        &mut self,
        runtime: &mut impl SendRuntime,
        slot: u8,
        request: [u8; 16],
        operation: RequestOperation,
        capture: Option<crate::composer::Capture>,
    ) -> RequestResult {
        if slot >= 2 {
            return Err("invalid_context");
        }
        if matches!(&operation, RequestOperation::Send(text) if !valid_text(text)) {
            return Err("invalid_text");
        }
        if self.conflict {
            return Err("request_conflict");
        }
        let pending = match self.pending() {
            Ok(pending) => pending,
            Err(_)
                if matches!(operation, RequestOperation::Status)
                    && matches!(&self.store, Ok(IntentBackend::Account(_))) =>
            {
                // A fixed authenticated account context may still answer a
                // read-only inquiry. Unreadable composer state never proves
                // absence of an original and cannot authorize Retry or clear.
                let status = lookup_request(runtime, slot, request)?;
                if status.is_none() && lookup_request(runtime, 1 - slot, request)?.is_some() {
                    return Err("context_conflict");
                }
                let mut report = RequestReport::from_status(status);
                report.protected = self.protected.then_some(true);
                report.draft_clear_pending = true;
                return Ok(report);
            }
            Err(error) => return Err(error),
        };
        if let Some(intent) = pending {
            self.remember(&intent);
            if intent.request == request {
                if intent.slot != slot {
                    return Err("context_conflict");
                }
                if let RequestOperation::Send(text) = operation {
                    return Err(if intent.text == text.as_str() && intent.capture == capture {
                        "request_known"
                    } else {
                        "text_conflict"
                    });
                }
                if let Some(op) = runtime.operation() {
                    op.protected();
                }
                self.reconcile_intent(
                    runtime,
                    intent,
                    matches!(operation, RequestOperation::Retry),
                );
                return self.request_report();
            }
            if matches!(operation, RequestOperation::Send(_)) {
                return Err("pending_request");
            }
        }
        if let RequestOperation::Send(text) = operation {
            runtime.check_new_send(slot, request)?;
            self.prepare_and_dispatch(runtime, slot, request, text, capture);
            return self.request_report();
        }
        let status = lookup_request(runtime, slot, request)?;
        if status.is_none() && lookup_request(runtime, 1 - slot, request)?.is_some() {
            return Err("context_conflict");
        }
        match operation {
            RequestOperation::Send(_) => unreachable!("new sends returned after local preparation"),
            RequestOperation::Retry if status.is_none() => Err("unknown_request"),
            RequestOperation::Status | RequestOperation::Retry => {
                let report = RequestReport::from_status(status);
                if let (Some(_), Some(op)) = (status, runtime.operation()) {
                    op.verified(report.clone());
                }
                Ok(report)
            }
        }
    }

    /// Explicitly resume the captured original, never a newly generated ID.
    /// A definitive read-only miss permits preparation with that same body;
    /// unavailable/conflicting reads never authorize a new dispatch.
    pub(super) fn resume(
        &mut self,
        runtime: &mut impl SendRuntime,
        slot: u8,
        request: [u8; 16],
        text: Zeroizing<String>,
    ) -> RequestResult {
        self.resume_captured(runtime, slot, request, text, None)
    }
    pub(crate) fn resume_captured(
        &mut self,
        runtime: &mut impl SendRuntime,
        slot: u8,
        request: [u8; 16],
        text: Zeroizing<String>,
        capture: Option<crate::composer::Capture>,
    ) -> RequestResult {
        if !valid_text(&text) {
            return Err("invalid_text");
        }
        if let Some(intent) = self.pending()? {
            if intent.request == request
                && (intent.text != text.as_str()
                    || capture.as_ref().is_some_and(|capture| capture.reply.is_some()
                        && intent.capture.as_ref() != Some(capture)))
            {
                return Err("text_conflict");
            }
        }
        match self.request(runtime, slot, request, RequestOperation::Retry) {
            Err("unknown_request") => self.request_captured(
                runtime,
                slot,
                request,
                RequestOperation::Send(text),
                capture,
            ),
            result => result,
        }
    }

    fn request_report(&self) -> RequestResult {
        if self.clear_pending()
            && let Some((_, receipt)) = self.known
        {
            let mut report = RequestReport::from_status(Some(RequestStatus2 {
                receipt,
                delivery: if receipt.event.is_some() {
                    Delivery2::Materialized
                } else {
                    Delivery2::Queued
                },
            }));
            report.protected = Some(true);
            report.draft_clear_pending = true;
            return Ok(report);
        }
        let state = match self.progress {
            Progress::Unconfirmed => RequestState::Unconfirmed,
            Progress::RetryAvailable => RequestState::RetryAvailable,
            Progress::Queued => RequestState::Queued,
            Progress::Materialized => RequestState::Materialized,
            Progress::Delivered => RequestState::Delivered,
            Progress::DraftRejected if self.is_reply() => RequestState::Refused,
            Progress::Conflict => return Err("request_conflict"),
            _ => return Err("storage_blocked"),
        };
        Ok(RequestReport {
            state,
            protected: Some(self.protected),
            event_id: self.event.map(|event| super::artifact::hex(&event)),
            draft_clear_pending: self.reply_waiting_for_event(),
        })
    }
    fn is_reply(&self) -> bool {
        self.item.as_ref().and_then(|item| item.capture.as_ref()).is_some_and(|capture| capture.reply.is_some())
    }

    fn reply_waiting_for_event(&self) -> bool {
        self.is_reply() && self.protected && self.progress == Progress::Queued
    }

    fn retire_reply(&mut self, intent: &Intent) {
        if self.store.as_ref().is_ok_and(|store| store.retire_reply(intent).is_ok()) {
            self.known = None;
            self.event = None;
            self.busy = false;
            self.protected = false;
            self.progress = Progress::DraftRejected;
        } else {
            self.progress = Progress::StorageBlocked;
        }
    }
    fn clear_pending(&self) -> bool {
        matches!(self.progress, Progress::StorageBlocked)
            && self.known.is_some()
            && self.item.as_ref().is_some_and(|item| {
                item.capture.as_ref().is_some_and(|capture| {
                    !self
                        .store
                        .as_ref()
                        .is_ok_and(|store| store.clear_confirmed(capture, item.request))
                })
            })
    }

    pub(super) fn refresh(&mut self, runtime: &mut impl SendRuntime) {
        self.reconcile(runtime, false);
    }

    pub(super) fn refresh_for_display(&mut self, runtime: &mut impl SendRuntime) {
        // A healthy published empty slot suppresses idle presenter reads only.
        // Send, Retry and request readback still inspect the protected operation.
        if matches!(self.progress, Progress::Empty | Progress::DraftRejected | Progress::Materialized | Progress::Delivered)
            && !self.busy
            && matches!(&self.store, Ok(IntentBackend::Account(store)) if store.idle_for_display())
        {
            return;
        }
        self.refresh(runtime);
    }

    pub(super) fn retry(&mut self, runtime: &mut impl SendRuntime) {
        self.reconcile(runtime, true);
    }

    fn reconcile(&mut self, runtime: &mut impl SendRuntime, retry: bool) {
        if self.conflict {
            return;
        }
        let intent = match self.pending() {
            Ok(None) => {
                self.busy = false;
                if !matches!(
                    self.progress,
                    Progress::Materialized | Progress::Delivered | Progress::DraftRejected
                ) {
                    self.progress = Progress::Empty;
                    self.item = None;
                    self.event = None;
                }
                return;
            }
            Ok(Some(intent)) => intent,
            Err(_) => return,
        };
        self.remember(&intent);
        self.reconcile_intent(runtime, intent, retry);
    }

    fn reconcile_intent(
        &mut self,
        runtime: &mut impl SendRuntime,
        mut intent: Intent,
        retry: bool,
    ) {
        if intent.phase == Phase::Conflict {
            self.conflict = true;
            self.progress = Progress::Conflict;
            return;
        }
        if self
            .known
            .is_some_and(|(request, _)| request != intent.request)
        {
            self.conflict = true;
            self.progress = Progress::StorageBlocked;
            return;
        }
        match runtime.lookup_original(&intent) {
            Ok(OriginalStatus::Accepted(status)) => self.accept(intent, status, runtime.operation()),
            Ok(OriginalStatus::Terminal) => self.retire_reply(&intent),
            Ok(OriginalStatus::UnknownRequest) if self.known.is_some() || matches!(intent.phase, Phase::Accepted { .. }) => {
                self.block_conflict(&mut intent);
            }
            Ok(OriginalStatus::UnknownRequest) if retry => self.dispatch(runtime, intent),
            Ok(OriginalStatus::UnknownRequest) => self.progress = Progress::RetryAvailable,
            Err(MessageError2::RequestIdConflict) => self.block_conflict(&mut intent),
            Err(_) => self.progress = Progress::Unconfirmed,
        }
    }

    fn dispatch(&mut self, runtime: &mut impl SendRuntime, mut intent: Intent) {
        match runtime.send_original(&intent) {
            Ok(receipt) => {
                if receipt.event.is_none() && intent.capture.as_ref().is_some_and(|capture| capture.reply.is_some()) {
                    self.known = Some((intent.request, receipt));
                    self.progress = Progress::Queued;
                    return;
                }
                if let Some(op) = runtime.operation() {
                    let mut report = RequestReport::from_status(Some(RequestStatus2 {
                        receipt,
                        delivery: if receipt.event.is_some() {
                            Delivery2::Materialized
                        } else {
                            Delivery2::Queued
                        },
                    }));
                    report.protected = Some(true);
                    // Queue proof can outlive this call. It does not yet prove
                    // the matching captured composer tombstone was published.
                    report.draft_clear_pending = intent.capture.is_some();
                    op.verified(report);
                }
                self.known = Some((intent.request, receipt));
                self.event = receipt.event;
                let phase = Phase::Accepted {
                    queue_sequence: receipt.queue_sequence,
                };
                self.progress = if self
                    .store
                    .as_ref()
                    .is_ok_and(|s| s.transition(&mut intent, phase).is_ok())
                {
                    if receipt.event.is_some() {
                        Progress::Materialized
                    } else {
                        Progress::Queued
                    }
                } else {
                    Progress::StorageBlocked
                };
                if self.progress != Progress::StorageBlocked
                    && let Some(op) = runtime.operation()
                {
                    let mut report = RequestReport::from_status(Some(RequestStatus2 {
                        receipt,
                        delivery: if receipt.event.is_some() {
                            Delivery2::Materialized
                        } else {
                            Delivery2::Queued
                        },
                    }));
                    report.protected = Some(true);
                    op.verified(report);
                }
            }
            Err(MessageError2::RequestIdConflict) => self.block_conflict(&mut intent),
            Err(MessageError2::InvalidInput) if self.is_reply() => self.retire_reply(&intent),
            Err(_) => self.progress = Progress::Unconfirmed,
        }
    }

    fn accept(
        &mut self,
        mut intent: Intent,
        status: RequestStatus2,
        control: Option<&OperationControl>,
    ) {
        let phase = Phase::Accepted {
            queue_sequence: status.receipt.queue_sequence,
        };
        if matches!(intent.phase, Phase::Accepted { .. }) && intent.phase != phase
            || self.known.is_some_and(|(_, prior)| {
                prior.queue_sequence != status.receipt.queue_sequence
                    || prior.event.is_some() && prior.event != status.receipt.event
            })
        {
            self.block_conflict(&mut intent);
            return;
        }
        if let Some(op) = control {
            let mut report = RequestReport::from_status(Some(status));
            report.protected = Some(true);
            report.draft_clear_pending = intent.capture.is_some();
            op.verified(report);
        }
        self.known = Some((intent.request, status.receipt));
        self.event = status.receipt.event;
        if status.delivery == Delivery2::Queued && intent.capture.as_ref().is_some_and(|capture| capture.reply.is_some()) {
            self.progress = Progress::Queued;
            return;
        }
        let Ok(store) = &self.store else {
            return;
        };
        if store.transition(&mut intent, phase).is_err() {
            self.progress = Progress::StorageBlocked;
            return;
        }
        if let Some(op) = control {
            let mut report = RequestReport::from_status(Some(status));
            report.protected = Some(true);
            op.verified(report);
        }
        self.progress = match status.delivery {
            Delivery2::Queued => Progress::Queued,
            _ if store.remove_accepted(&intent).is_err() => Progress::StorageBlocked,
            Delivery2::Materialized => Progress::Materialized,
            Delivery2::Delivered => Progress::Delivered,
        };
        if matches!(self.progress, Progress::Materialized | Progress::Delivered) {
            self.known = None;
            self.busy = false;
            self.protected = false;
            if let Some(op) = control {
                let mut report = RequestReport::from_status(Some(status));
                report.protected = Some(false);
                op.verified(report);
            }
        }
    }

    fn block_conflict(&mut self, intent: &mut Intent) {
        // Keep the in-memory latch even if persisting Conflict itself fails.
        self.conflict = true;
        self.progress = Progress::Conflict;
        if let Ok(store) = &self.store {
            let _ = store.transition(intent, Phase::Conflict);
        }
    }
}

fn lookup_request(
    runtime: &mut impl SendRuntime,
    slot: u8,
    request: [u8; 16],
) -> Result<Option<RequestStatus2>, &'static str> {
    runtime
        .lookup(slot, request)
        .map_err(|_| "status_unavailable")
}

pub(super) fn check_new_request(
    runtime: &mut (impl SendRuntime + ?Sized), slot: u8, request: [u8; 16],
) -> Result<(), &'static str> {
    if runtime.lookup(slot, request).map_err(|_| "status_unavailable")?.is_some() {
        return Err("request_known");
    }
    if runtime.lookup(1 - slot, request).map_err(|_| "status_unavailable")?.is_some() {
        return Err("context_conflict");
    }
    runtime.check_send(slot).map_err(|_| "send_unavailable")
}
