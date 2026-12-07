use super::*;
pub use crate::ordered_dialog::runtime2::search::SearchProgress;
use crate::ordered_dialog::runtime2::search::{IDLE, SearchPage};
use kilogram_state::indexed_dialog::reading::Point;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(100);
const STATUS: Duration = Duration::from_millis(500);
const PREVIEW_REFRESH: Duration = Duration::from_millis(850);

#[derive(Clone)]
pub struct SearchPreview {
    pub point: Point,
    pub page: Arc<ReadingPage>,
    pub serial: u64,
    binding: u64,
}

#[derive(Clone, Default)]
pub struct SearchView {
    pub page: Option<Arc<SearchPage>>,
    pub preview: Option<SearchPreview>,
    pub pending: bool,
    pub problem: Option<String>,
    #[cfg(debug_assertions)]
    pub timings: std::collections::VecDeque<crate::ordered_dialog::runtime2::search::SearchTiming>,
    valid_at: Option<Instant>,
}

impl SearchView {
    pub fn fresh(&self) -> bool {
        self.valid_at
            .is_some_and(|time| time.elapsed() < Duration::from_secs(2))
    }
}

pub(in crate::peer_chat) enum SearchJob {
    Begin {
        target: ReadingSelection,
        query: String,
    },
    Step {
        token: String,
        step: u64,
        next_page: bool,
    },
    Status(String),
    Open {
        target: ReadingSelection,
        token: String,
        page: u64,
        event: String,
        binding: u64,
    },
    Refresh {
        target: ReadingSelection,
        point: Point,
        binding: u64,
    },
    Cancel(String),
}

pub(in crate::peer_chat) enum SearchReply {
    Page(SearchPage),
    View(Point, ReadingPage, u64),
    Status,
    Cancelled,
}

#[derive(Default)]
pub(super) struct SearchPort {
    selection: Option<ReadingSelection>,
    generation: u64,
    serial: u64,
    next_step: Option<Instant>,
    next_status: Option<Instant>,
    next_refresh: Option<Instant>,
    deadline: Option<Instant>,
    next: Option<SearchJob>,
    retire: Option<String>,
    parked: bool,
    view: SearchView,
}

impl SearchPort {
    fn reset(&mut self, selection: Option<ReadingSelection>) -> Result<()> {
        self.generation = self
            .generation
            .checked_add(1)
            .context("Граница сеанса поиска")?;
        if let Some(page) = &self.view.page {
            self.retire = Some(page.token.clone());
        }
        self.selection = selection;
        self.view = SearchView::default();
        self.next = None;
        self.next_step = None;
        self.next_status = None;
        self.next_refresh = None;
        self.deadline = None;
        Ok(())
    }
}

impl AppHandle {
    pub fn search_park(&self, parked: bool) {
        if let Ok(mut state) = self.port.search.try_lock() {
            state.parked = parked;
        }
    }
    pub fn search_select(&self, selection: Option<ReadingSelection>) {
        if let Ok(mut state) = self.port.search.try_lock()
            && state.selection != selection
            && state.reset(selection).is_err()
        {
            state.view.problem = Some("Граница сеанса поиска".into());
        }
    }

    pub fn search_view(&self, selection: ReadingSelection) -> Option<SearchView> {
        let state = self.port.search.try_lock().ok()?;
        (state.selection == Some(selection)).then(|| state.view.clone())
    }

    pub fn search_query(&self, selection: ReadingSelection, query: Option<String>) -> Result<()> {
        self.ui.check_open()?;
        let mut state = self
            .port
            .search
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Поиск занят"))?;
        ensure!(state.selection == Some(selection), "Переписка изменилась");
        if query.is_none()
            && state.view.page.is_none()
            && state.view.preview.is_none()
            && !state.view.pending
            && state.next.is_none()
        {
            state.view.problem = None;
            return Ok(());
        }
        state.reset(Some(selection))?;
        if let Some(query) = query {
            ensure!(
                query.len() <= 256 && query.chars().count() <= 96,
                "Слишком длинный запрос"
            );
            state.next = Some(SearchJob::Begin {
                target: selection,
                query,
            });
            state.view.pending = true;
        }
        Ok(())
    }

    pub fn search_continue(
        &self,
        selection: ReadingSelection,
        token: &str,
        page: u64,
    ) -> Result<()> {
        self.ui.check_open()?;
        let mut state = self
            .port
            .search
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Поиск занят"))?;
        ensure!(
            state.selection == Some(selection) && !state.view.pending && state.view.fresh(),
            "Страница поиска изменилась"
        );
        let current = state
            .view
            .page
            .as_ref()
            .filter(|current| {
                current.token == token
                    && current.page == page
                    && current.progress == SearchProgress::Continue
            })
            .context("Продолжение недоступно")?;
        let step = current.step.checked_add(1).context("Граница поиска")?;
        state.next = Some(SearchJob::Step {
            token: token.to_owned(),
            step,
            next_page: true,
        });
        state.view.pending = true;
        state.view.problem = None;
        Ok(())
    }

    pub fn search_open(
        &self,
        selection: ReadingSelection,
        token: &str,
        page: u64,
        event: &str,
        binding: u64,
    ) -> Result<()> {
        self.ui.check_open()?;
        let mut state = self
            .port
            .search
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Поиск занят"))?;
        ensure!(
            state.selection == Some(selection)
                && !state.view.pending
                && state.view.fresh()
                && state
                    .view
                    .page
                    .as_ref()
                    .is_some_and(|current| current.token == token
                        && current.page == page
                        && current.hits.iter().any(|hit| hit.event == event)),
            "Результат устарел"
        );
        state.next = Some(SearchJob::Open {
            target: selection,
            token: token.to_owned(),
            page,
            event: event.to_owned(),
            binding,
        });
        state.view.pending = true;
        state.view.problem = None;
        Ok(())
    }

    pub fn search_return(&self, selection: ReadingSelection) -> Result<()> {
        let mut state = self
            .port
            .search
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Поиск занят"))?;
        ensure!(
            state.selection == Some(selection) && !state.view.pending,
            "Переписка изменилась"
        );
        state.view.preview = None;
        state.next_refresh = None;
        Ok(())
    }
}

impl Port {
    pub(in crate::peer_chat) fn search_work(&self, now: Instant) -> Option<(u64, SearchJob)> {
        let mut state = self.search.lock().ok()?;
        if state.parked && state.retire.is_none() {
            return None;
        }
        if state.deadline.is_some_and(|deadline| now >= deadline) && state.next.is_none() {
            let selection = state.selection;
            if state.reset(selection).is_ok() {
                state.view.problem = Some("Сеанс завершён. Начните новый поиск".into());
                drop(state);
                (self.repaint)();
                state = self.search.lock().ok()?;
            }
        }
        let generation = state.generation;
        if let Some(job) = state.next.take() {
            if matches!(job, SearchJob::Begin { .. }) {
                state.retire = None; // Owner Begin atomically supersedes the older session.
            }
            return Some((generation, job));
        }
        if let Some(token) = state.retire.take() {
            return Some((generation, SearchJob::Cancel(token)));
        }
        let selection = state.selection?;
        if let Some(preview) = state.view.preview.clone()
            && state.next_refresh.is_some_and(|when| now >= when)
        {
            state.next_refresh = Some(now + PREVIEW_REFRESH);
            return Some((
                generation,
                SearchJob::Refresh {
                    target: selection,
                    point: preview.point,
                    binding: preview.binding,
                },
            ));
        }
        let page = state.view.page.clone()?;
        if page.progress == SearchProgress::Scanning
            && state.view.preview.is_none()
            && state.next_step.is_some_and(|when| now >= when)
        {
            return Some((
                generation,
                SearchJob::Step {
                    token: page.token.clone(),
                    step: page.step.checked_add(1)?,
                    next_page: false,
                },
            ));
        }
        if state.next_status.is_some_and(|when| now >= when) {
            return Some((generation, SearchJob::Status(page.token.clone())));
        }
        None
    }

    pub(in crate::peer_chat) fn search_finish(
        &self,
        generation: u64,
        job: &SearchJob,
        result: Result<SearchReply>,
    ) {
        let Ok(mut state) = self.search.lock() else {
            return;
        };
        if state.generation != generation {
            if let Ok(SearchReply::Page(page)) = result {
                state.retire = Some(page.token);
            }
            return;
        }
        let time = Instant::now();
        match result {
            Ok(SearchReply::Page(page)) => {
                if matches!(
                    job,
                    SearchJob::Begin { .. }
                        | SearchJob::Step {
                            next_page: true,
                            ..
                        }
                ) {
                    state.deadline = Some(time + IDLE);
                }
                #[cfg(debug_assertions)]
                if let Some(timing) = &page.timing {
                    if state.view.timings.len() == 16 {
                        state.view.timings.pop_front();
                    }
                    state.view.timings.push_back(timing.clone());
                }
                state.view.page = Some(Arc::new(page));
                state.view.valid_at = Some(time);
                state.next_step = Some(time + TICK);
                state.next_status = Some(time + STATUS);
            }
            Ok(SearchReply::Status) => {
                state.view.valid_at = Some(time);
                state.next_status = Some(time + STATUS);
                drop(state);
                (self.repaint)();
                return;
            }
            Ok(SearchReply::View(point, page, binding)) => {
                if matches!(job, SearchJob::Open { .. }) {
                    let Some(serial) = state.serial.checked_add(1) else {
                        state.view.pending = false;
                        state.view.problem = Some("Граница переходов поиска".into());
                        return;
                    };
                    state.serial = serial;
                    state.deadline = Some(time + IDLE);
                    state.view.preview = Some(SearchPreview {
                        point,
                        page: Arc::new(page),
                        serial,
                        binding,
                    });
                    state.next_refresh = Some(time + PREVIEW_REFRESH);
                } else if let Some(preview) = state
                    .view
                    .preview
                    .as_mut()
                    .filter(|preview| preview.point == point && preview.binding == binding)
                {
                    preview.page = Arc::new(page);
                }
            }
            Ok(SearchReply::Cancelled) => return,
            Err(error) => {
                match job {
                    SearchJob::Open { .. } => state.next_status = Some(time),
                    SearchJob::Refresh { .. } => {
                        state.view.preview = None;
                        state.next_refresh = None;
                    }
                    _ => {
                        if let Some(page) = state.view.page.take() {
                            state.retire = Some(page.token.clone());
                        }
                        state.view.valid_at = None;
                    }
                }
                state.view.problem = Some(error.to_string());
            }
        }
        // A status or refresh issued before the user's new intent cannot clear
        // that intent's pending flag.
        state.view.pending = state.next.is_some();
        drop(state);
        (self.repaint)();
    }
}
