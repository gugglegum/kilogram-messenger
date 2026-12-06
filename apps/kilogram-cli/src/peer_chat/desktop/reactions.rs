use super::*;
use kilogram_protocol::{reactions_v1::Choice, replies_v1::Version};
use kilogram_state::indexed_dialog::reactions::{SetDesired, Summary};
use std::{collections::VecDeque, time::Instant};

const DISPLAY_LIMIT: usize = 32;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::peer_chat) struct ReactionKey {
    pub selection: ReadingSelection,
    pub binding: u64,
    pub surface: u64,
    pub event: String,
    pub version: Version,
}

#[derive(Clone, Debug, Default)]
pub struct ReactionView {
    pub summary: Option<Summary>,
    pub pending_local: bool,
    pub notice: Option<String>,
}

#[derive(Clone)]
pub(in crate::peer_chat) enum ReactionWork {
    Summary(ReactionKey),
    Choose(ReactionKey, Option<Choice>),
    Readback(ReactionKey, SetDesired),
}

#[derive(Default)]
pub(super) struct ReactionPort {
    #[cfg(all(debug_assertions, feature = "verification-scoped-fixture"))]
    fixture_composer_available: bool,
    summaries: VecDeque<(ReactionKey, Instant, Option<Summary>)>,
    refresh: VecDeque<ReactionKey>,
    choices: VecDeque<(ReactionKey, Option<Choice>)>,
    pending: Vec<(ReactionKey, Option<(Instant, SetDesired)>)>,
    notices: VecDeque<(ReactionKey, String)>,
}

impl AppHandle {
    fn reaction_composer_ready(&self) -> Option<bool> {
        #[cfg(all(debug_assertions, feature = "verification-scoped-fixture"))]
        if self.port.reactions.try_lock().ok()?.fixture_composer_available {
            return Some(true);
        }
        self.port.state.try_lock().ok().map(|state| {
            state
                .view
                .composers
                .as_ref()
                .is_some_and(|snapshot| snapshot.available)
        })
    }

    fn reaction_key(
        &self,
        selection: ReadingSelection,
        binding: u64,
        surface: u64,
        event: &str,
        version: Version,
    ) -> Result<ReactionKey> {
        let view = self.reading_view().context("Проверяю переписку")?;
        ensure!(
            view.selection == Some(selection)
                && view.expanded == Some(selection)
                && view
                    .summaries
                    .get(&selection.target)
                    .and_then(Option::as_ref)
                    .is_some_and(|summary| summary.binding == binding),
            "Переписка изменилась"
        );
        Ok(ReactionKey {
            selection,
            binding,
            surface,
            event: event.to_owned(),
            version,
        })
    }

    pub fn reaction_view(
        &self,
        selection: ReadingSelection,
        binding: u64,
        surface: u64,
        event: &str,
        version: Version,
    ) -> Option<ReactionView> {
        let key = self
            .reaction_key(selection, binding, surface, event, version)
            .ok()?;
        let composer_ready = self.reaction_composer_ready()?;
        let mut state = self.port.reactions.try_lock().ok()?;
        let cached = state
            .summaries
            .iter()
            .find(|(row, _, _)| *row == key)
            .cloned();
        if cached
            .as_ref()
            .is_none_or(|(_, instant, _)| instant.elapsed() >= Duration::from_secs(1))
            && state.refresh.len() < DISPLAY_LIMIT
            && !state.refresh.contains(&key)
        {
            state.refresh.push_back(key.clone());
        }
        let same_target = |candidate: &ReactionKey| {
            candidate.selection.target == key.selection.target
                && candidate.event == key.event
                && candidate.version == key.version
        };
        Some(ReactionView {
            summary: cached
                .and_then(|(_, _, summary)| summary)
                .map(|mut summary| {
                    summary.can_choose &= composer_ready;
                    summary
                }),
            pending_local: state
                .pending
                .iter()
                .any(|(candidate, _)| same_target(candidate)),
            notice: state
                .notices
                .iter()
                .find(|(candidate, _)| *candidate == key)
                .map(|(_, text)| text.clone()),
        })
    }

    pub fn reaction_choose(
        &self,
        selection: ReadingSelection,
        binding: u64,
        surface: u64,
        event: &str,
        version: Version,
        choice: Option<Choice>,
    ) -> Result<()> {
        self.ui.check_open()?;
        let key = self.reaction_key(selection, binding, surface, event, version)?;
        ensure!(
            self.reaction_composer_ready() == Some(true),
            "Ввод в этом профиле недоступен"
        );
        let mut state = self
            .port
            .reactions
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Проверяю реакцию"))?;
        ensure!(
            state.pending.len() < 4
                && !state.pending.iter().any(|(candidate, _)| {
                    candidate.selection.target == key.selection.target
                        && candidate.event == key.event
                        && candidate.version == key.version
                }),
            "Проверяем сохранение реакции"
        );
        state.pending.push((key.clone(), None));
        state.notices.retain(|(candidate, _)| *candidate != key);
        state.choices.push_back((key, choice));
        Ok(())
    }
}

#[cfg(all(debug_assertions, feature = "verification-scoped-fixture"))]
pub struct ReactionTestPort(pub AppHandle);

#[cfg(all(debug_assertions, feature = "verification-scoped-fixture"))]
impl ReactionTestPort {
    pub fn new() -> Result<Self> {
        let handle = AppHandle::fixture_with_repaint(Arc::new(|| {}))?;
        handle.port.reactions.lock().map_err(|_| anyhow::anyhow!("Fixture presenter"))?
            .fixture_composer_available = true;
        Ok(Self(handle))
    }

    pub fn select(&self, selection: ReadingSelection, summary: kilogram_state::indexed_dialog::reading::Summary) {
        self.0.reading_select(Some(selection));
        self.0.port.reading_overview(vec![selection.target], Some(selection), vec![Some(summary)], None);
    }

    pub fn publish(&self, selection: ReadingSelection, binding: u64, surface: u64, event: &str, version: Version) {
        self.0.port.reaction_finish(
            ReactionKey { selection, binding, surface, event: event.into(), version },
            Some(Summary { totals: [1, 0, 0, 0, 0], own: Some(Choice::Like), delivery: None,
                can_choose: true, private: false, confirmed: 0, not_applied: 0 }),
            None, None, false,
        );
    }

    pub fn take_choice(&self) -> Option<(u64, Version, Option<Choice>)> {
        let (key, choice) = self.0.port.reactions.lock().ok()?.choices.pop_front()?;
        Some((key.binding, key.version, choice))
    }
}

impl Port {
    pub(in crate::peer_chat) fn reaction_work(&self) -> Option<ReactionWork> {
        let mut state = self.reactions.lock().ok()?;
        if let Some((key, choice)) = state.choices.pop_front() {
            return Some(ReactionWork::Choose(key, choice));
        }
        if let Some((key, Some((retry, command)))) =
            state.pending.iter_mut().find(|(_, pending)| {
                pending
                    .as_ref()
                    .is_some_and(|(next, _)| *next <= Instant::now())
            })
        {
            *retry = Instant::now() + Duration::from_secs(1);
            return Some(ReactionWork::Readback(key.clone(), *command));
        }
        state.refresh.pop_front().map(ReactionWork::Summary)
    }

    pub(in crate::peer_chat) fn reaction_finish(
        &self,
        key: ReactionKey,
        summary: Option<Summary>,
        notice: Option<String>,
        uncertain: Option<SetDesired>,
        completed_choice: bool,
    ) {
        let Ok(mut state) = self.reactions.lock() else {
            return;
        };
        if completed_choice {
            if let Some(command) = uncertain {
                if let Some((_, pending)) = state
                    .pending
                    .iter_mut()
                    .find(|(candidate, _)| *candidate == key)
                {
                    *pending = Some((Instant::now() + Duration::from_secs(1), command));
                }
            } else {
                state.pending.retain(|(candidate, _)| *candidate != key);
            }
        }
        if summary.is_some() || !completed_choice {
            state
                .summaries
                .retain(|(candidate, _, _)| *candidate != key);
            if state.summaries.len() == DISPLAY_LIMIT {
                state.summaries.pop_front();
            }
            state
                .summaries
                .push_back((key.clone(), Instant::now(), summary));
        } else if completed_choice {
            state
                .summaries
                .retain(|(candidate, _, _)| *candidate != key);
        }
        if summary.is_some() || notice.is_some() {
            state.notices.retain(|(candidate, _)| *candidate != key);
        }
        if let Some(notice) = notice {
            if state.notices.len() == DISPLAY_LIMIT {
                state.notices.pop_front();
            }
            state.notices.push_back((key, notice));
        }
        drop(state);
        (self.repaint)();
    }
}

#[cfg(test)]
pub(crate) fn assert_delayed_reaction_summary(
    target: kilogram_state::indexed_dialog::reading::Target,
    reading: kilogram_state::indexed_dialog::reading::Summary,
    event: [u8; 32],
    stale: Summary,
    mut current: Summary,
) -> Result<()> {
    let handle = AppHandle::fixture_with_repaint(Arc::new(|| {}))?;
    let old = ReadingSelection {
        target,
        generation: 1,
    };
    let away = ReadingSelection {
        target: kilogram_state::indexed_dialog::reading::Target::Room([71; 32]),
        generation: 2,
    };
    let back = ReadingSelection {
        target,
        generation: 3,
    };
    let version = Version::OriginalText;
    let event = artifact::hex(&event);
    handle.reading_select(Some(old));
    handle
        .port
        .reading_overview(vec![target], Some(old), vec![Some(reading.clone())], None);
    ensure!(
        handle
            .reaction_view(old, reading.binding, 10, &event, version)
            .is_some_and(|view| view.summary.is_none())
    );
    let Some(ReactionWork::Summary(held)) = handle.port.reaction_work() else {
        anyhow::bail!("Expected held reaction lookup")
    };
    handle.reading_select(Some(away));
    handle.reading_select(Some(back));
    handle
        .port
        .reading_overview(vec![target], Some(back), vec![Some(reading.clone())], None);
    handle
        .port
        .reaction_finish(held, Some(stale), None, None, false);
    ensure!(
        handle
            .reaction_choose(
                old,
                reading.binding,
                10,
                &event,
                version,
                Some(Choice::Like)
            )
            .is_err()
    );
    ensure!(
        handle
            .reaction_view(back, reading.binding, 11, &event, version)
            .is_some_and(|view| view.summary.is_none())
    );
    let Some(ReactionWork::Summary(job)) = handle.port.reaction_work() else {
        anyhow::bail!("Expected current reaction lookup")
    };
    handle
        .port
        .reaction_finish(job, Some(current), None, None, false);
    // The test port has no Composer. The real facade must keep the received
    // summary and suppress its choice action in this profile state.
    current.can_choose = false;
    ensure!(
        handle
            .reaction_view(back, reading.binding, 11, &event, version)
            .is_some_and(|view| view.summary == Some(current))
    );
    ensure!(
        handle
            .reaction_view(old, reading.binding, 10, &event, version)
            .is_none()
    );
    println!(
        "REACTION_HELD_PRESENTER generation_aba=true stale_action_refused=true current_projection=true"
    );
    Ok(())
}
