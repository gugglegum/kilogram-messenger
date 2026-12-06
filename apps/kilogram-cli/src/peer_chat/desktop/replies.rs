use super::*;
use kilogram_protocol::replies_v1::{CapturedTarget, Version};
use kilogram_state::indexed_dialog::reading::Point;

#[derive(Clone)]
pub enum ReplyAction {
    Capture { event: String, version: Version },
    Draft { target: CapturedTarget },
    Preview { event: String },
    Open { token: String },
    RefreshRoomFile { point: Point },
}

#[derive(Clone)]
pub struct ReplyCard {
    pub text: Zeroizing<String>,
    pub file: bool,
    pub version: Version,
}

#[derive(Clone)]
pub enum ReplyTargetRow {
    Direct(Box<HistoryRow>),
    Room(Box<GroupRow>),
}

#[derive(Clone)]
pub enum ReplyResult {
    Captured(CapturedTarget, ReplyCard),
    Draft(CapturedTarget, ReplyCard),
    Preview(Option<(ReplyCard, String)>),
    Open(Point, ReplyTargetRow),
    Refused(String),
}

#[derive(Default)]
pub(super) struct ReplyPort {
    selection: Option<ReadingSelection>,
    serial: u64,
    job: Option<(u64, ReadingSelection, u64, ReplyAction)>,
    result: Option<(Option<u64>, ReplyResult)>,
}

#[cfg(all(debug_assertions, feature = "verification-scoped-fixture"))]
pub struct ReplyTestPort(pub AppHandle);

#[cfg(all(debug_assertions, feature = "verification-scoped-fixture"))]
impl ReplyTestPort {
    pub fn new() -> Result<Self> {
        Ok(Self(AppHandle::fixture_with_repaint(Arc::new(|| {}))?))
    }

    pub fn select(&self, selection: Option<ReadingSelection>, summary: Option<kilogram_state::indexed_dialog::reading::Summary>) {
        self.0.reading_select(selection);
        self.0.reply_select(selection);
        if let Some((selection, summary)) = selection.zip(summary) {
            self.0.port.reading_overview(vec![selection.target], Some(selection), vec![Some(summary)], Some(1));
        }
    }

    pub fn take(&self) -> Option<(u64, ReadingSelection, u64, ReplyAction)> {
        self.0.port.reply_work()
    }

    pub fn finish(&self, serial: u64, selection: ReadingSelection, result: ReplyResult) {
        self.0.port.reply_finish(serial, selection, Ok((1, result)));
    }

    pub fn while_busy(&self, action: impl FnOnce()) -> Result<()> {
        let _held = self.0.port.replies.try_lock().map_err(|_| anyhow::anyhow!("Test reply lock"))?;
        action();
        Ok(())
    }
}

impl AppHandle {
    pub fn reply_select(&self, selection: Option<ReadingSelection>) {
        let Ok(mut state) = self.port.replies.try_lock() else {
            return;
        };
        if state.selection != selection {
            state.selection = selection;
            state.job = None;
            state.result = None;
        }
    }

    pub fn reply_submit(
        &self,
        selection: ReadingSelection,
        binding: u64,
        action: ReplyAction,
    ) -> Result<u64> {
        self.ui.check_open()?;
        let selected = self.reading_view().context("Проверяю переписку")?;
        ensure!(
            selected.selection == Some(selection)
                && selected.expanded == Some(selection)
                && selected
                    .summaries
                    .get(&selection.target)
                    .and_then(Option::as_ref)
                    .is_some_and(|summary| summary.binding == binding),
            "Переписка изменилась"
        );
        let mut state = self
            .port
            .replies
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Проверяю ответ"))?;
        ensure!(state.selection == Some(selection), "Переписка изменилась");
        state.serial = state
            .serial
            .checked_add(1)
            .context("Граница просмотра ответов")?;
        state.job = Some((state.serial, selection, binding, action));
        state.result = None;
        Ok(state.serial)
    }

    pub fn reply_result(
        &self,
        serial: u64,
        selection: ReadingSelection,
    ) -> Option<(Option<u64>, ReplyResult)> {
        let mut state = self.port.replies.try_lock().ok()?;
        if state.serial != serial || state.selection != Some(selection) {
            return None;
        }
        state.result.take()
    }
}

impl Port {
    pub(in crate::peer_chat) fn reply_work(
        &self,
    ) -> Option<(u64, ReadingSelection, u64, ReplyAction)> {
        self.replies.lock().ok()?.job.take()
    }

    pub(in crate::peer_chat) fn reply_finish(
        &self,
        serial: u64,
        selection: ReadingSelection,
        result: Result<(u64, ReplyResult)>,
    ) {
        if let Ok(mut state) = self.replies.lock()
            && state.serial == serial
            && state.selection == Some(selection)
        {
            state.result = Some(match result {
                Ok((projection, result)) => (Some(projection), result),
                Err(error) => (None, ReplyResult::Refused(error.to_string())),
            });
            drop(state);
            (self.repaint)();
        }
    }
}
