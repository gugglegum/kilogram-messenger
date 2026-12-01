//! Input-side association for the one displayed renewal prompt. No authority is
//! inferred from a command string, a newly current transaction or queued input.
use super::*;
use kilogram_first_dialog::renewal::DecisionSubject;
use std::sync::atomic::AtomicU64;

#[derive(Clone, Debug)]
struct Ticket {
    generation: u64,
    subject: DecisionSubject,
}
#[derive(Debug)]
pub(super) struct Input {
    pub text: String,
    ticket: Option<Arc<Ticket>>,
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
    display: Mutex<Display>,
}
impl Prompts {
    pub fn clear(&self) {
        self.visible.store(0, Ordering::Release);
        if let Ok(mut d) = self.display.lock() {
            d.current = None;
        }
    }
    /// Called by the stdin producer BEFORE bounded-channel send (which may
    /// block). Never wait for a new prompt and stamp an old input with it.
    fn capture(&self, text: String) -> Input {
        let ticket = if matches!(text.as_str(), "/renew-accept" | "/renew-decline") {
            let generation = self.visible.load(Ordering::Acquire);
            self.display.try_lock().ok().and_then(|d| {
                d.current
                    .as_ref()
                    .filter(|t| generation != 0 && t.generation == generation)
                    .cloned()
            })
        } else {
            None
        };
        Input { text, ticket }
    }
    pub fn publish(&self, subject: DecisionSubject, emit: impl FnOnce() -> bool) -> Result<bool> {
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
        if !emit() {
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
        let mut d = self
            .display
            .lock()
            .map_err(|_| anyhow::anyhow!("Prompt unavailable"))?;
        ensure!(!stop.load(Ordering::Acquire), UserClosed);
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
        apply(&ticket.subject)
    }
}

pub(super) struct Ingress {
    sender: mpsc::SyncSender<Input>,
    prompts: Arc<Prompts>,
    stop: Arc<AtomicBool>,
    ui: Ui,
}
impl Ingress {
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
        let input = self.prompts.capture(text);
        self.sender
            .send(input)
            .map_err(|_| anyhow::anyhow!("Input closed"))
    }
    pub fn close(&self) {
        self.stop.store(true, Ordering::Release);
        self.prompts.clear();
        self.ui.phase(presentation::Phase::Closing);
    }
}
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
