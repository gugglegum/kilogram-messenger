//! Input-side association for the one displayed renewal prompt. No authority is
//! inferred from a command string, a newly current transaction or queued input.
use super::*;
use kilogram_first_dialog::renewal::DecisionSubject;
use std::sync::atomic::AtomicU64;

#[derive(Clone, Debug)]
pub(in crate::peer_chat) struct Ticket {
    pub generation: u64,
    pub subject: Subject,
    revoked: u64,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::peer_chat) enum Subject {
    Renewal(DecisionSubject),
    Confirmation { command: String, subject: String },
}
pub(super) struct Input {
    pub text: String,
    pub(in crate::peer_chat) ticket: Option<Arc<Ticket>>,
    pub target: Option<Arc<selection::Target>>,
    pub selection: Option<selection::Change>,
    pub intent: Intent,
    pub action: Option<u64>,
}
impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Input")
            .field("bytes", &self.text.len())
            .field("ticket", &self.ticket.as_ref().map(|t| t.generation))
            .field("action", &self.action)
            .finish()
    }
}
#[derive(Default)]
pub(in crate::peer_chat) enum Intent {
    #[default]
    Terminal,
    Message {
        request: [u8; 16],
    },
    Request {
        request: [u8; 16],
        retry: bool,
    },
    Add {
        label: Option<String>,
        invitation: Option<String>,
    },
    CancelAdd {
        relationship: String,
        metadata: String,
        operation: String,
    },
    ScopedUpgrade(super::desktop::ScopedUpgradeAction),
    ScopedInvite(super::desktop::ScopedInviteAction),
    ScopedAdvance(super::desktop::ScopedAdvanceAction),
    ScopedRecovery(crate::ordered_dialog::runtime2::scoped_recovery::Operation, Zeroizing<String>),
    ScopedDisclosure(super::desktop::ScopedDisclosureAction),
    RecoveryDiscovery { expected: u64, enabled: bool, scope: Option<kilogram_state::indexed_dialog::RecoveryScope> },
    RecoveryPrepare {
        target: kilogram_runtime_ipc::account3::ContextRef3,
        request: kilogram_runtime_ipc::account3::RecoveryPrepareAction,
    },
    RecoveryPropose { scope: kilogram_state::indexed_dialog::RecoveryScope, expected: u64 },
    RecoveryReview { scope: kilogram_state::indexed_dialog::RecoveryScope, expected: u64, displayed: String },
    RecoveryRefuse { scope: kilogram_state::indexed_dialog::RecoveryScope, expected: u64, displayed: String },
    RecoveryReplaceRoom { scope: kilogram_state::indexed_dialog::RecoveryScope, expected: u64, request: crate::peer_app::RoomReplacementChoice },
    RecoveryPrepareRoom { room: String, request: crate::peer_app::RoomPreparationAction },
    RecoveryFinal { scope: kilogram_state::indexed_dialog::RecoveryScope, expected: u64, displayed: String },
    Select,
    Accept,
    Decline,
    Renew,
    RenewAccept,
    RenewDecline,
    Saved,
}
impl Input {
    pub fn as_str(&self) -> &str {
        match self.intent {
            Intent::Accept => "/accept",
            Intent::Decline => "/decline",
            Intent::Renew => "/renew",
            Intent::RenewAccept => "/renew-accept",
            Intent::RenewDecline => "/renew-decline",
            Intent::Saved => "/saved",
            _ => &self.text,
        }
    }
}
#[derive(Default)]
struct Display {
    next: u64,
    current: Option<Arc<Ticket>>,
    exclusive: Option<Subject>,
}
#[derive(Default)]
pub(super) struct Prompts {
    visible: AtomicU64,
    revoked: AtomicU64,
    exhausted: AtomicBool,
    rejected: AtomicU64,
    display: Mutex<Display>,
    pub selection: selection::Selection,
    deferred_presentation: AtomicBool,
}
impl Prompts {
    pub fn take_rejected(&self) -> u64 {
        self.rejected.swap(0, Ordering::AcqRel)
    }
    pub fn clear(&self) {
        self.visible.store(0, Ordering::Release);
        if self
            .revoked
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
            .is_err()
        {
            self.exhausted.store(true, Ordering::Release);
        }
        if let Ok(mut d) = self.display.try_lock() {
            d.current = None;
        }
    }
    /// Called by the stdin producer BEFORE nonblocking bounded admission.
    /// Never wait for a new prompt and stamp an old input with it.
    fn capture(&self, text: String) -> Input {
        let ticket = if text.starts_with('/') && !self.exhausted.load(Ordering::Acquire) {
            let generation = self.visible.load(Ordering::Acquire);
            self.display.try_lock().ok().and_then(|d| {
                d.current
                    .as_ref()
                    .filter(|t| {
                        generation != 0
                            && t.generation == generation
                            && match &t.subject {
                                Subject::Renewal(_) => {
                                    matches!(text.as_str(), "/renew-accept" | "/renew-decline")
                                }
                                Subject::Confirmation { command, .. } => &text == command,
                            }
                    })
                    .cloned()
            })
        } else {
            None
        };
        let target = self.selection.capture();
        Input {
            text,
            ticket,
            target,
            selection: None,
            intent: Intent::Terminal,
            action: None,
        }
    }
    pub fn defer_presentation(&self) {
        self.deferred_presentation.store(true, Ordering::Release);
        self.selection.defer_presentation();
    }
    pub fn reserve_confirmation(&self, command: &str, subject: &str) -> Result<()> {
        self.clear();
        let mut d = self
            .display
            .lock()
            .map_err(|_| anyhow::anyhow!("Decision scope"))?;
        ensure!(
            d.exclusive.is_none(),
            "Another exact decision scope is active"
        );
        d.exclusive = Some(Subject::Confirmation {
            command: command.into(),
            subject: subject.into(),
        });
        Ok(())
    }
    pub fn release_confirmation(&self, command: &str, subject: &str) {
        if let Ok(mut d) = self.display.lock()
            && d.exclusive.as_ref()
                == Some(&Subject::Confirmation {
                    command: command.into(),
                    subject: subject.into(),
                })
        {
            d.exclusive = None;
        }
        self.clear();
    }
    pub fn clear_background(&self) {
        if let Ok(mut d) = self.display.try_lock()
            && d.exclusive.is_none()
        {
            self.visible.store(0, Ordering::Release);
            d.current = None;
            if self
                .revoked
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
                .is_err()
            {
                self.exhausted.store(true, Ordering::Release);
            }
        }
    }
    pub fn offer(&self) -> Option<Arc<Ticket>> {
        self.try_offer().ok().flatten()
    }
    pub fn try_offer(&self) -> Result<Option<Arc<Ticket>>> {
        let d = self.display.try_lock().map_err(|_|anyhow::anyhow!("Decision observation unavailable"))?;
        Ok(d.current
            .as_ref()
            .filter(|t| t.revoked == self.revoked.load(Ordering::Acquire))
            .cloned())
    }
    /// Withdraw only this exact, non-modal initial offer. The caller has a
    /// conclusive current Local/membership observation; lock contention is not
    /// absence. A replacement, renewal or reserved confirmation is untouched.
    pub fn retire_initial(&self, expected: &Arc<Ticket>) -> Result<bool> {
        if !matches!(&expected.subject, Subject::Confirmation { command, .. } if command == "/accept") {
            return Ok(false);
        }
        let mut display = self.display.try_lock().map_err(|_| anyhow::anyhow!("Decision observation unavailable"))?;
        if display.exclusive.is_some() {
            return Ok(false);
        }
        if display.current.as_ref().is_some_and(|t| Arc::ptr_eq(t, expected)) {
            self.visible.store(0, Ordering::Release);
            display.current = None;
        }
        // A different current ticket is also conclusive proof that the old
        // visual projection may be forgotten, without revoking that successor.
        Ok(true)
    }
    #[cfg(test)]
    pub(in crate::peer_chat) fn while_observation_locked<T>(&self, inspect:impl FnOnce()->T)->Result<T> {
        let _held=self.display.lock().map_err(|_|anyhow::anyhow!("Test decision lock"))?;
        Ok(inspect())
    }
    pub fn present(&self, ticket: &Arc<Ticket>) -> Result<()> {
        let d = self
            .display
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Decision presentation busy"))?;
        ensure!(
            ticket.revoked == self.revoked.load(Ordering::Acquire)
                && d.current.as_ref().is_some_and(|t| Arc::ptr_eq(t, ticket))
                && !self.exhausted.load(Ordering::Acquire),
            "Decision changed before presentation"
        );
        self.visible.store(ticket.generation, Ordering::Release);
        Ok(())
    }
    pub fn captured(
        &self,
        ticket: &Arc<Ticket>,
        intent: Intent,
        target: Option<Arc<selection::Target>>,
        action: u64,
    ) -> Result<Input> {
        let current = self.offer().context("No current decision")?;
        ensure!(
            Arc::ptr_eq(&current, ticket)
                && self.visible.load(Ordering::Acquire) == ticket.generation,
            "Decision is not presented"
        );
        Ok(Input {
            text: String::new(),
            ticket: Some(ticket.clone()),
            target,
            selection: None,
            intent,
            action: Some(action),
        })
    }
    pub fn publish(&self, subject: DecisionSubject, emit: impl FnOnce() -> bool) -> Result<bool> {
        self.publish_subject(Subject::Renewal(subject), emit)
    }
    pub fn publish_confirmation(
        &self,
        command: &str,
        subject: &str,
        emit: impl FnOnce() -> bool,
    ) -> Result<bool> {
        self.publish_subject(
            Subject::Confirmation {
                command: command.into(),
                subject: subject.into(),
            },
            emit,
        )
    }
    fn publish_subject(&self, subject: Subject, emit: impl FnOnce() -> bool) -> Result<bool> {
        ensure!(
            !self.exhausted.load(Ordering::Acquire),
            "Prompt generation exhausted"
        );
        let revoked = self.revoked.load(Ordering::Acquire);
        let mut d = self
            .display
            .lock()
            .map_err(|_| anyhow::anyhow!("Prompt unavailable"))?;
        if d.exclusive.as_ref().is_some_and(|s| s != &subject) {
            return Ok(false);
        }
        if d.current
            .as_ref()
            .is_some_and(|t| t.subject == subject && t.revoked == revoked)
            && (self.visible.load(Ordering::Acquire) != 0
                || self.deferred_presentation.load(Ordering::Acquire))
        {
            return Ok(false);
        }
        self.visible.store(0, Ordering::Release);
        d.current = None;
        d.next = d
            .next
            .checked_add(1)
            .context("Prompt generation exhausted")?;
        let generation = d.next;
        let ticket = Arc::new(Ticket {
            generation,
            subject,
            revoked,
        });
        d.current = Some(ticket.clone());
        drop(d);
        if !emit() || revoked != self.revoked.load(Ordering::Acquire) {
            return Ok(false);
        }
        if !self.deferred_presentation.load(Ordering::Acquire) {
            let d = self
                .display
                .lock()
                .map_err(|_| anyhow::anyhow!("Prompt unavailable"))?;
            if ticket.revoked != self.revoked.load(Ordering::Acquire)
                || !d.current.as_ref().is_some_and(|t| Arc::ptr_eq(t, &ticket))
            {
                return Ok(false);
            }
            self.visible.store(generation, Ordering::Release);
        }
        Ok(true)
    }
    /// Caller holds the SAME Local/Setup mutex used for receive/replacement.
    /// Validate before invoking any persistence or signer. A consumed ticket
    /// is revoked even if the state action subsequently fails.
    pub fn apply<T>(
        &self,
        input: &Input,
        subject: &DecisionSubject,
        stop: &AtomicBool,
        apply: impl FnOnce(&DecisionSubject) -> Result<T>,
    ) -> Result<T> {
        self.apply_subject(input, &Subject::Renewal(subject.clone()), stop, || {
            apply(subject)
        })
    }
    pub fn apply_confirmation<T>(
        &self,
        input: &Input,
        command: &str,
        subject: &str,
        stop: &AtomicBool,
        apply: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.apply_subject(
            input,
            &Subject::Confirmation {
                command: command.into(),
                subject: subject.into(),
            },
            stop,
            apply,
        )
    }
    fn apply_subject<T>(
        &self,
        input: &Input,
        subject: &Subject,
        stop: &AtomicBool,
        apply: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let mut d = self
            .display
            .lock()
            .map_err(|_| anyhow::anyhow!("Prompt unavailable"))?;
        ensure!(
            !stop.load(Ordering::Acquire) && !self.exhausted.load(Ordering::Acquire),
            UserClosed
        );
        let ticket = input
            .ticket
            .as_ref()
            .context("No displayed renewal decision; confirm the current prompt")?;
        ensure!(
            self.visible.load(Ordering::Acquire) == ticket.generation
                && d.current
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, ticket))
                && &ticket.subject == subject,
            "Renewal prompt changed; fresh confirmation required"
        );
        self.visible.store(0, Ordering::Release);
        d.current = None;
        drop(d);
        apply()
    }
}

#[derive(Clone)]
pub(super) struct Ingress {
    sender: mpsc::SyncSender<Input>,
    prompts: Arc<Prompts>,
    stop: Arc<AtomicBool>,
    ui: Ui,
}
impl Ingress {
    pub fn stop_out_of_band(&self) {
        self.stop.store(true, Ordering::Release);
        self.prompts.clear();
        self.prompts.selection.close();
    }
    pub fn submit(&self, input: Input) -> Result<()> {
        ensure!(!self.stop.load(Ordering::Acquire), UserClosed);
        self.sender
            .try_send(input)
            .map_err(|e| anyhow::anyhow!("Input not queued: {e}"))
    }
    pub fn read_lines(&self, input: &mut impl BufRead) {
        loop {
            let mut line = String::new();
            match input.by_ref().take(32 * 1024 + 1).read_line(&mut line) {
                Ok(0) | Err(_) => {
                    self.close();
                    break;
                }
                Ok(_) if line.len() > 32 * 1024 => {
                    self.close();
                    break;
                }
                Ok(_) => {
                    let text = line.trim_end_matches(['\r', '\n']);
                    let quit = text == "/quit";
                    if self.line(text.to_owned()).is_err() || quit {
                        break;
                    }
                }
            }
        }
    }
    /// Production ingress is also used by controlled-interleaving regressions.
    pub fn line(&self, text: String) -> Result<()> {
        if text == "/quit" {
            self.close();
            return Ok(());
        }
        ensure!(!self.stop.load(Ordering::Acquire), UserClosed);
        // Read-only commands never enter the decision queue or capture/revoke a ticket.
        if self.ui.readonly(&text) {
            return Ok(());
        }
        // Clear before queue admission. Never block the SINGLE stdin producer:
        // a following typed line must be captured before a later display.
        let selection = match self
            .prompts
            .selection
            .begin_ingress(&text, || self.prompts.clear())
        {
            Ok(selection) => selection,
            Err(error) => {
                self.close();
                return Err(error);
            }
        };
        let mut input = self.prompts.capture(text);
        input.selection = selection;
        match self.sender.try_send(input) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                let _ =
                    self.prompts
                        .rejected
                        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                            Some(n.saturating_add(1))
                        });
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.close();
                bail!("Input closed")
            }
        }
        Ok(())
    }
    pub fn close(&self) {
        self.stop_out_of_band();
        self.ui.phase(presentation::Phase::Closing);
    }
}

#[path = "selection.rs"]
pub(super) mod selection;
pub(super) struct Scope(Arc<Prompts>);
impl Scope {
    pub fn new(prompts: Arc<Prompts>) -> Self {
        prompts.clear();
        Self(prompts)
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        self.0.clear();
    }
}

impl Ui {
    pub(super) fn channel(jsonl: bool) -> (Self, Ingress) {
        let (sender, receiver) = mpsc::sync_channel(16);
        let prompts = Arc::new(Prompts::default());
        let stop = Arc::new(AtomicBool::new(false));
        let ui = Self {
            jsonl,
            input: Arc::new(Mutex::new(receiver)),
            stop: stop.clone(),
            shutdown: stop.clone(),
            prompts: prompts.clone(),
            progress: Arc::new(Mutex::new(presentation::Progress::new(jsonl))),
            upgrade: Arc::new(Mutex::new(None)),
            account_status: Arc::new(Mutex::new(None)),
            tools: None,
            desktop: None,
            #[cfg(debug_assertions)]
            qualification: false,
        };
        (
            ui.clone(),
            Ingress {
                sender,
                prompts,
                stop,
                ui,
            },
        )
    }
}
