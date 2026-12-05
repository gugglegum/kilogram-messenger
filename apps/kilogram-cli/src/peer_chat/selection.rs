//! The displayed recipient is captured at INPUT INGRESS, never at dequeue.
use super::super::*;
use kilogram_state::indexed_dialog::contacts::{ContextRef, MAX_RELATIONSHIPS};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;

// Current and previous conversations can each own two display choices per card.
pub(in crate::peer_chat) const MAX_DISPLAY_CHOICES: usize = 4 * MAX_RELATIONSHIPS;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::peer_chat) struct Binding {
    pub account: [u8; 32],
    pub incarnation: [u8; 32],
    pub context: ContextRef,
    pub peer_account: [u8; 32],
    pub peer_device: [u8; 32],
    pub peer_certificate: [u8; 32],
}
impl Binding {
    pub fn draft_binding(&self) -> kilogram_first_dialog::composer::ContextBinding {
        kilogram_first_dialog::composer::ContextBinding {
            account: artifact::hex(&self.account),
            incarnation: artifact::hex(&self.incarnation),
            relationship: artifact::hex(&self.context.relationship),
            context: artifact::hex(&self.context.context),
            peer_account: artifact::hex(&self.peer_account),
            peer_device: artifact::hex(&self.peer_device),
            peer_certificate: artifact::hex(&self.peer_certificate),
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::peer_chat) struct Target {
    pub binding: Binding,
    pub generation: u64,
}
#[derive(Clone, Debug)]
pub(in crate::peer_chat) struct Change {
    origin: Arc<()>,
    generation: u64,
    choices: u64,
    pub desired: Option<Binding>,
}
#[derive(Clone, Debug)]
pub(in crate::peer_chat) struct Choice {
    origin: Arc<()>,
    generation: u64,
    pub label: String,
    pub binding: Binding,
}
impl Choice {
    pub fn generation(&self) -> u64 {
        self.generation
    }
}
#[derive(Default)]
struct Display {
    origin: Arc<()>,
    choices_generation: u64,
    pending: u64,
    choices: BTreeMap<String, Binding>,
    current: Option<Arc<Target>>,
    closed: bool,
}
#[derive(Default)]
pub(in crate::peer_chat) struct Selection {
    visible: AtomicU64,
    barrier: AtomicU64,
    display: Mutex<Display>,
    deferred_presentation: AtomicBool,
    stopped: AtomicBool,
}
impl Selection {
    pub fn suspend(&self) -> Result<()> {
        self.revoke_visible()?;
        if let Ok(mut d) = self.display.try_lock() {
            d.current = None;
            d.pending = 0;
        }
        Ok(())
    }
    pub fn defer_presentation(&self) {
        self.deferred_presentation.store(true, Ordering::Release);
    }
    pub fn listed(&self) -> Vec<Choice> {
        self.try_listed().unwrap_or_default()
    }
    pub fn try_listed(&self) -> Result<Vec<Choice>> {
        let d = self
            .display
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Choice observation unavailable"))?;
        Ok(d.choices
            .iter()
            .map(|(label, binding)| Choice {
                origin: d.origin.clone(),
                generation: d.choices_generation,
                label: label.clone(),
                binding: binding.clone(),
            })
            .collect())
    }
    pub fn begin_choice(&self, choice: &Choice, revoke: impl FnOnce()) -> Result<Change> {
        let generation = self.revoke_visible()?;
        revoke();
        let mut d = self
            .display
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Selection busy; input remains unbound"))?;
        ensure!(
            !d.closed && self.barrier.load(Ordering::Acquire) == generation,
            "Selection superseded"
        );
        d.current = None;
        d.pending = generation;
        let valid = Arc::ptr_eq(&d.origin, &choice.origin)
            && d.choices_generation == choice.generation
            && d.choices.get(&choice.label) == Some(&choice.binding);
        Ok(Change {
            origin: d.origin.clone(),
            generation,
            choices: d.choices_generation,
            desired: valid.then(|| choice.binding.clone()),
        })
    }
    #[cfg(test)]
    pub fn offered(&self) -> Option<Arc<Target>> {
        self.try_offered().ok().flatten()
    }
    pub fn begin_default_choice(&self, choice: &Choice, revoke: impl FnOnce()) -> Result<Option<Change>> {
        ensure!(!self.stopped.load(Ordering::Acquire), UserClosed);
        let mut display = self.display.lock().map_err(|_| anyhow::anyhow!("Selection unavailable"))?;
        let prior = self.barrier.load(Ordering::Acquire);
        if display.closed || display.pending != 0 && display.pending == prior
            || display.current.as_ref().is_some_and(|target| target.generation == prior)
            || !Arc::ptr_eq(&display.origin, &choice.origin) || display.choices_generation != choice.generation
            || display.choices.get(&choice.label) != Some(&choice.binding)
        {
            return Ok(None);
        }
        let generation = prior.checked_add(1).context("Selection generation exhausted")?;
        if self.barrier.compare_exchange(prior, generation, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return Ok(None);
        }
        display.current = None;
        display.pending = generation;
        let change = Change { origin: display.origin.clone(), generation, choices: display.choices_generation,
            desired: Some(choice.binding.clone()) };
        self.visible.store(0, Ordering::Release);
        drop(display);
        revoke();
        Ok(Some(change))
    }
    pub fn try_offered(&self) -> Result<Option<Arc<Target>>> {
        if self.stopped.load(Ordering::Acquire) {
            return Ok(None);
        }
        let display = self
            .display
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Selection observation unavailable"))?;
        Ok(display
            .current
            .as_ref()
            .filter(|t| self.barrier.load(Ordering::Acquire) == t.generation)
            .cloned())
    }
    #[cfg(test)]
    pub(in crate::peer_chat) fn while_observation_locked<T>(
        &self,
        inspect: impl FnOnce() -> T,
    ) -> Result<T> {
        let _held = self
            .display
            .lock()
            .map_err(|_| anyhow::anyhow!("Test selection lock"))?;
        Ok(inspect())
    }
    pub fn present(&self, target: &Arc<Target>) -> Result<()> {
        ensure!(!self.stopped.load(Ordering::Acquire), UserClosed);
        let d = self
            .display
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Selection presentation busy"))?;
        ensure!(
            !d.closed
                && self.barrier.load(Ordering::Acquire) == target.generation
                && d.current.as_ref().is_some_and(|t| Arc::ptr_eq(t, target)),
            "Selection changed before presentation"
        );
        self.visible.store(target.generation, Ordering::Release);
        Ok(())
    }
    fn revoke_visible(&self) -> Result<u64> {
        self.visible.store(0, Ordering::Release);
        self.barrier
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
            .map(|n| n + 1)
            .map_err(|_| anyhow::anyhow!("Selection generation exhausted"))
    }
    pub fn choices(&self, choices: BTreeMap<String, Binding>) -> Result<()> {
        ensure!(choices.len() <= MAX_DISPLAY_CHOICES, "Conversation display capacity");
        for (name, b) in &choices {
            ensure!(
                !name.is_empty() && name.len() <= 128 && !name.chars().any(char::is_control),
                "Conversation label"
            );
            ensure!(
                ![
                    b.account,
                    b.incarnation,
                    b.context.relationship,
                    b.context.context,
                    b.peer_account,
                    b.peer_device,
                    b.peer_certificate
                ]
                .contains(&[0; 32])
                    && b.account != b.peer_account,
                "Conversation binding"
            );
        }
        let mut display = self
            .display
            .lock()
            .map_err(|_| anyhow::anyhow!("Selection unavailable"))?;
        if display.choices == choices && !display.closed {
            return Ok(());
        }
        self.revoke_visible()?;
        ensure!(!display.closed, UserClosed);
        display.choices_generation = display
            .choices_generation
            .checked_add(1)
            .context("Choice generation exhausted")?;
        display.current = None;
        display.pending = 0;
        display.choices = choices;
        Ok(())
    }
    pub fn begin(&self, text: &str) -> Result<Option<Change>> {
        self.begin_ingress(text, || {})
    }
    pub fn begin_ingress(
        &self,
        text: &str,
        revoke_prompt: impl FnOnce(),
    ) -> Result<Option<Change>> {
        let label = command_label(text);
        let Some(label) = label else { return Ok(None) };
        let prior = if text.starts_with("/use ") {
            self.capture()
        } else {
            None
        };
        // This happens before lock acquisition as well as before channel send.
        let generation = self.revoke_visible()?;
        revoke_prompt();
        let mut display = self
            .display
            .lock()
            .map_err(|_| anyhow::anyhow!("Selection unavailable"))?;
        ensure!(!display.closed, UserClosed);
        ensure!(
            self.barrier.load(Ordering::Acquire) == generation,
            "Selection superseded before queue"
        );
        display.current = None;
        display.pending = generation;
        let desired = if text.starts_with("/use ") {
            prior.and_then(|target| {
                let name = display
                    .choices
                    .iter()
                    .find(|(_, b)| **b == target.binding)?
                    .0;
                let base = name.strip_suffix("/2").unwrap_or(name);
                let name = if label == "1" {
                    base.into()
                } else {
                    format!("{base}/2")
                };
                display.choices.get(&name).cloned()
            })
        } else {
            display.choices.get(label).cloned()
        };
        Ok(Some(Change {
            origin: display.origin.clone(),
            generation: display.pending,
            choices: display.choices_generation,
            desired,
        }))
    }
    pub fn publish(
        &self,
        change: &Change,
        emit: impl FnOnce(&Binding) -> bool,
    ) -> Result<Arc<Target>> {
        let mut display = self
            .display
            .lock()
            .map_err(|_| anyhow::anyhow!("Selection unavailable"))?;
        ensure!(
            Arc::ptr_eq(&display.origin, &change.origin)
                && self.barrier.load(Ordering::Acquire) == change.generation
                && !display.closed
                && display.pending == change.generation
                && display.choices_generation == change.choices,
            "Selection superseded"
        );
        let binding = change
            .desired
            .clone()
            .context("Conversation was not in the displayed list")?;
        ensure!(emit(&binding), "Selection output failed");
        ensure!(
            self.barrier.load(Ordering::Acquire) == change.generation,
            "Selection superseded during output"
        );
        let target = Arc::new(Target {
            binding,
            generation: change.generation,
        });
        display.current = Some(target.clone());
        display.pending = 0;
        if !self.deferred_presentation.load(Ordering::Acquire) {
            self.visible.store(target.generation, Ordering::Release);
        }
        Ok(target)
    }
    pub fn capture(&self) -> Option<Arc<Target>> {
        if self.stopped.load(Ordering::Acquire) {
            return None;
        }
        let generation = self.visible.load(Ordering::Acquire);
        if generation == 0 || self.barrier.load(Ordering::Acquire) != generation {
            return None;
        }
        self.display
            .try_lock()
            .ok()?
            .current
            .as_ref()
            .filter(|t| {
                t.generation == generation && self.barrier.load(Ordering::Acquire) == generation
            })
            .cloned()
    }
    pub fn is_current(&self, target: &Arc<Target>) -> bool {
        self.capture()
            .is_some_and(|shown| Arc::ptr_eq(&shown, target))
    }
    pub fn close(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.revoke_visible();
        if let Ok(mut display) = self.display.try_lock() {
            display.closed = true;
            display.pending = 0;
            display.current = None;
            display.choices.clear();
        }
    }
}

fn command_label(text: &str) -> Option<&str> {
    if let Some(label) = text.strip_prefix("/chat ") {
        (!label.is_empty() && label.len() <= 128 && !label.chars().any(char::is_control))
            .then_some(label)
    } else if matches!(text, "/use 1" | "/use 2") {
        Some(&text[5..])
    } else {
        None
    }
}
#[cfg(test)]
#[path = "selection_tests.rs"]
mod tests;
