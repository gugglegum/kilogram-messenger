use super::*;
use kilogram_state::indexed_dialog::reading::{Change, Mark, Point, Summary, Target};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadingSelection {
    pub target: Target,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadingRoomProjection {
    pub selection: ReadingSelection,
    pub binding: u64,
    pub through: Point,
}

#[derive(Clone)]
pub enum ReadingPage {
    Direct { rows: Vec<HistoryRow>, cursor: String, finished: bool, at_end: bool },
    Room(GroupPage),
}

#[derive(Clone, Default)]
pub struct ReadingView {
    pub projection: Option<u64>,
    pub summaries: Arc<BTreeMap<Target, Option<Summary>>>,
    pub selection: Option<ReadingSelection>,
    pub expanded: Option<ReadingSelection>,
    pub page: Option<(u64, Arc<ReadingPage>, Option<Point>)>,
    pub room_projection: Option<(ReadingRoomProjection, Arc<GroupPage>)>,
    pub pending: bool,
    pub problem: Option<String>,
}

pub(in crate::peer_chat) enum ReadingWork {
    Mark(Mark),
    Open { binding: u64, point: Point },
    Next(ReadingPage),
}

#[derive(Default)]
pub(super) struct ReadingPort {
    view: ReadingView,
    queue: VecDeque<(u64, ReadingSelection, ReadingWork)>,
    next: u64,
    active: Option<(u64, ReadingSelection)>,
    room_projection: Option<ReadingRoomProjection>,
}

impl ChoiceRef {
    pub fn reading_target(&self) -> Target {
        let context = &self.choice.binding.context;
        Target::Direct(kilogram_state::indexed_dialog::contacts::ContextRef {
            relationship: context.relationship, context: context.context,
        })
    }
}

impl AppHandle {
    pub fn reading_view(&self) -> Option<ReadingView> {
        self.port.reading.try_lock().ok().map(|state| state.view.clone())
    }

    pub fn reading_select(&self, selection: Option<ReadingSelection>) {
        let Ok(mut state) = self.port.reading.try_lock() else { return };
        if state.view.selection != selection {
            state.view.selection = selection;
            state.view.expanded = None;
            state.view.page = None;
            state.room_projection = None;
            state.view.room_projection = None;
            state.view.pending = false;
            state.view.problem = None;
            state.queue.clear();
        }
    }

    fn reading_submit(&self, selection: ReadingSelection, work: ReadingWork) -> Result<()> {
        self.ui.check_open()?;
        let mut state = self.port.reading.try_lock().map_err(|_| anyhow::anyhow!("Навигация занята"))?;
        ensure!(state.view.selection == Some(selection) && state.view.expanded == Some(selection), "Переписка изменилась");
        ensure!(state.queue.len() < 4, "Дождитесь сохранения позиции");
        state.next = state.next.checked_add(1).context("Граница навигации")?;
        let id = state.next;
        state.queue.push_back((id, selection, work));
        state.view.pending = true;
        state.view.problem = None;
        Ok(())
    }

    pub fn reading_mark(&self, selection: ReadingSelection, binding: u64, change: Change) -> Result<()> {
        self.reading_submit(selection, ReadingWork::Mark(Mark { target: selection.target, binding, change }))
    }

    pub fn reading_open(&self, selection: ReadingSelection, binding: u64, point: Point) -> Result<()> {
        self.reading_submit(selection, ReadingWork::Open { binding, point })
    }

    pub fn reading_next(&self, selection: ReadingSelection, page_id: u64) -> Result<()> {
        let page = self.port.reading.try_lock().map_err(|_| anyhow::anyhow!("Навигация занята"))?
            .view.page.as_ref().filter(|(id, _, _)| *id == page_id).map(|(_, page, _)| page.as_ref().clone())
            .context("Страница истории изменилась")?;
        self.reading_submit(selection, ReadingWork::Next(page))
    }

    pub fn reading_room_projection(&self, request: Option<ReadingRoomProjection>) {
        if let Ok(mut state) = self.port.reading.try_lock() {
            let request = request.filter(|request| state.view.expanded == Some(request.selection)
                && state.view.selection == Some(request.selection)
                && matches!(request.selection.target, Target::Room(_)) && matches!(request.through, Point::Room(_)));
            if request != state.room_projection {
                state.room_projection = request;
                state.view.room_projection = None;
            }
        }
    }
}

impl Port {
    pub(in crate::peer_chat) fn reading_catalogue(&self) -> (Vec<Target>, Option<ReadingSelection>) {
        let mut targets = BTreeMap::new();
        if let Ok(state) = self.state.lock() {
            for contact in &state.view.contacts {
                for conversation in &contact.conversations {
                    targets.insert(conversation.choice.reading_target(), ());
                }
            }
        }
        if let Ok(groups) = self.groups.lock() {
            for id in groups.reading_ids() {
                if let Ok(id) = kilogram_runtime_ipc::ordered2::id(id) {
                    targets.insert(Target::Room(id), ());
                }
            }
        }
        let selected = self.reading.lock().ok().and_then(|state| state.view.selection);
        (targets.into_keys().collect(), selected)
    }

    pub(in crate::peer_chat) fn reading_work(&self) -> Option<(u64, ReadingSelection, ReadingWork)> {
        let mut state = self.reading.lock().ok()?;
        let (id, selection, work) = state.queue.pop_front()?;
        if state.view.selection != Some(selection) {
            return None;
        }
        state.active = Some((id, selection));
        Some((id, selection, work))
    }

    pub(in crate::peer_chat) fn reading_overview(
        &self, targets: Vec<Target>, selection: Option<ReadingSelection>, summaries: Vec<Option<Summary>>, projection: Option<u64>,
    ) {
        if targets.len() != summaries.len() { return; }
        if let Ok(mut state) = self.reading.lock() {
            if selection != state.view.selection { return; }
            let incoming = targets.into_iter().zip(summaries).collect();
            if *state.view.summaries == incoming && state.view.expanded == selection && state.view.projection == projection { return; }
            state.view.summaries = Arc::new(incoming);
            state.view.expanded = selection;
            state.view.projection = projection;
            drop(state);
            (self.repaint)();
        }
    }

    pub(in crate::peer_chat) fn reading_projection_work(&self) -> Option<ReadingRoomProjection> {
        let state = self.reading.lock().ok()?;
        if state.view.pending {
            return None;
        }
        state.room_projection
    }

    pub(in crate::peer_chat) fn reading_projection_finish(&self, request: ReadingRoomProjection, page: GroupPage) {
        if let Ok(mut state) = self.reading.lock() {
            if state.room_projection != Some(request) || state.view.pending
                || state.view.room_projection.as_ref().is_some_and(|(_, shown)| **shown == page)
            {
                return;
            }
            state.view.room_projection = Some((request, Arc::new(page)));
            drop(state);
            (self.repaint)();
        }
    }

    pub(in crate::peer_chat) fn reading_finish(&self, id: u64, selection: ReadingSelection,
        result: Result<(Option<Summary>, Option<ReadingPage>, Option<Point>)>,
    ) {
        if let Ok(mut state) = self.reading.lock() {
            if state.active != Some((id, selection)) { return; }
            state.active = None;
            if state.view.selection != Some(selection) { return; }
            state.view.pending = !state.queue.is_empty();
            match result {
                Ok((summary, page, point)) => {
                    if let Some(summary) = summary {
                        Arc::make_mut(&mut state.view.summaries).insert(selection.target, Some(summary));
                    }
                    if let Some(page) = page {
                        state.view.page = Some((id, Arc::new(page), point));
                    }
                }
                Err(error) => state.view.problem = Some(format!("Не удалось обновить позицию чтения: {error:#}")),
            }
            drop(state);
            (self.repaint)();
        }
    }

    pub(in crate::peer_chat) fn reading_direct_page(&self, value: &Value, role: u64) -> Result<ReadingPage> {
        let array = value["items"].as_array().context("Страница чтения")?;
        ensure!(array.len() <= 8, "Граница страницы чтения");
        let cursor = value["cursor"].as_str().context("Позиция чтения")?;
        kilogram_runtime_ipc::ordered2::HistoryCursor2::from_checkpoint(cursor)?;
        Ok(ReadingPage::Direct {
            rows: array.iter().map(|row| history_row(row, role)).collect::<Result<_>>()?,
            cursor: cursor.to_owned(), finished: value["finished"] == true, at_end: value["at_end"] == true,
        })
    }
}
