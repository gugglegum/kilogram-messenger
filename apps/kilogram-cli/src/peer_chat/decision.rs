//! Input-side association for the one displayed renewal prompt. No authority is
//! inferred from a command string, a newly current transaction or queued input.
use super::*;
use kilogram_first_dialog::renewal::DecisionSubject;
use std::sync::atomic::AtomicU64;

#[derive(Clone, Debug)]
struct Ticket {
    generation: u64,
    subject: Subject,
}
#[derive(Clone, Debug, Eq, PartialEq)]
enum Subject {
    Renewal(DecisionSubject),
    Confirmation { command: String, subject: String },
}
#[derive(Debug)]
pub(super) struct Input {
    pub text: String,
    ticket: Option<Arc<Ticket>>,
    pub target: Option<Arc<selection::Target>>,
    pub selection: Option<selection::Change>,
}
impl Input {
    pub fn as_str(&self) -> &str {
        &self.text
    }
}
#[derive(Default)]
struct Display {
    next: u64,
    current: Option<Arc<Ticket>>,
}
#[derive(Default)]
pub(super) struct Prompts {
    visible: AtomicU64,
    revoked: AtomicU64,
    exhausted: AtomicBool,
    rejected: AtomicU64,
    display: Mutex<Display>,
    pub selection: selection::Selection,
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
        if let Ok(mut d) = self.display.lock() {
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
        }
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
        if d.current.as_ref().is_some_and(|t| t.subject == subject)
            && self.visible.load(Ordering::Acquire) != 0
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
        if !emit() || revoked != self.revoked.load(Ordering::Acquire) {
            return Ok(false);
        }
        d.current = Some(Arc::new(Ticket {
            generation,
            subject,
        }));
        self.visible.store(generation, Ordering::Release);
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
        self.stop.store(true, Ordering::Release);
        self.prompts.clear();
        self.prompts.selection.close();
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
