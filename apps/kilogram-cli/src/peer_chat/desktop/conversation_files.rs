use super::*;
use crate::ordered_dialog::runtime2::conversation_files::{
    self, Begin, Card, CardRef, Cursor, Page, Progress, Step, Work,
};
use std::time::{Duration, Instant};

const SCAN_TICK: Duration = Duration::from_millis(100);
const CARD_TICK: Duration = Duration::from_millis(500);

#[derive(Clone, Default)]
pub struct ConversationFilesView {
    pub page: Option<Arc<Page>>,
    pub card: Option<Arc<Card>>,
    pub pending: bool,
    pub problem: Option<String>,
}

#[derive(Clone)]
pub(in crate::peer_chat) enum Job {
    Begin(Begin),
    Step(Step),
    Cancel(Cursor),
    Open {
        cursor: Cursor,
        original: CardRef,
        reading: Option<u64>,
        refresh: bool,
        export: Option<[u8; 32]>,
    },
    Action {
        cursor: Cursor,
        original: CardRef,
        shown: conversation_files::CopyState,
        action: conversation_files::Action,
    },
    ExportControl {
        cursor: Cursor,
        original: CardRef,
        request: [u8; 32],
        action: conversation_files::ExportAction,
    },
}

pub(in crate::peer_chat) enum Reply {
    Page(Page),
    Card(Card),
    Done,
}

impl Job {
    pub(in crate::peer_chat) fn work(&self, instance: [u8; 32]) -> Work {
        match self {
            Self::Begin(request) => Work::Begin {
                request: request.clone(),
                instance,
            },
            Self::Step(request) => Work::Step {
                request: request.clone(),
            },
            Self::Cancel(cursor) => Work::Cancel {
                cursor: cursor.clone(),
            },
            Self::Open {
                cursor,
                original,
                reading,
                refresh,
                export,
            } => Work::Open {
                cursor: cursor.clone(),
                original: original.clone(),
                reading: *reading,
                refresh: *refresh,
                export: *export,
            },
            Self::Action {
                cursor,
                original,
                shown,
                action,
            } => Work::Action {
                cursor: cursor.clone(),
                original: original.clone(),
                shown: *shown,
                action: action.clone(),
            },
            Self::ExportControl {
                cursor,
                original,
                request,
                action,
            } => Work::ExportControl {
                cursor: cursor.clone(),
                original: original.clone(),
                request: *request,
                action: *action,
            },
        }
    }

    pub(in crate::peer_chat) fn reply(&self, value: serde_json::Value) -> Result<Reply> {
        Ok(match self {
            Self::Begin(_) | Self::Step(_) => Reply::Page(serde_json::from_value(value)?),
            Self::Open { .. } => Reply::Card(serde_json::from_value(value)?),
            _ => Reply::Done,
        })
    }
}

#[derive(Default)]
pub(super) struct FilesPort {
    selection: Option<ReadingSelection>,
    generation: u64,
    serial: u64,
    begin: u64,
    visible: bool,
    next: Option<Job>,
    retired: Option<Cursor>,
    tick: Option<Instant>,
    reading: Option<u64>,
    export: Option<[u8; 32]>,
    retry: Option<Job>,
    halted: bool,
    view: ConversationFilesView,
}

impl FilesPort {
    fn reset(&mut self, selection: Option<ReadingSelection>) -> Result<()> {
        self.generation = self
            .generation
            .checked_add(1)
            .context("Граница сеанса файлов")?;
        if let Some(page) = &self.view.page {
            self.retired = Some(page.cursor.clone());
        }
        self.selection = selection;
        self.next = None;
        self.view = ConversationFilesView::default();
        self.retry = None;
        self.halted = false;
        self.reading = None;
        self.export = None;
        self.tick = None;
        Ok(())
    }

    fn enqueue(&mut self, job: Job) -> Result<()> {
        ensure!(
            self.next.is_none() && !self.view.pending,
            "Операция с файлом выполняется"
        );
        self.serial = self
            .serial
            .checked_add(1)
            .context("Граница сеанса файлов")?;
        self.next = Some(job);
        self.view.pending = true;
        self.view.problem = None;
        self.retry = None;
        Ok(())
    }

    fn step(&self, advance: bool, retry: bool) -> Result<Job> {
        let page = self.view.page.as_ref().context("Список обновляется")?;
        Ok(Job::Step(Step {
            cursor: page.cursor.clone(),
            sequence: page
                .sequence
                .checked_add(1)
                .context("Граница сеанса файлов")?,
            advance,
            retry,
        }))
    }
}

impl AppHandle {
    pub fn conversation_files_select(&self, selection: Option<ReadingSelection>, visible: bool) {
        if let Ok(mut state) = self.port.conversation_files.lock() {
            if selection != state.selection && state.reset(selection).is_err() {
                state.view.problem = Some("Граница сеанса файлов".into());
            }
            state.visible = visible;
        }
    }

    pub fn conversation_files_view(
        &self,
        selection: ReadingSelection,
    ) -> Option<ConversationFilesView> {
        let state = self.port.conversation_files.try_lock().ok()?;
        (state.selection == Some(selection)).then(|| state.view.clone())
    }

    fn conversation_files_port(
        &self,
        selection: ReadingSelection,
    ) -> Result<std::sync::MutexGuard<'_, FilesPort>> {
        self.ui.check_open()?;
        let state = self
            .port
            .conversation_files
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Панель файлов занята"))?;
        ensure!(
            state.selection == Some(selection) && state.visible,
            "Переписка изменилась"
        );
        Ok(state)
    }

    pub fn conversation_files_begin(
        &self,
        selection: ReadingSelection,
        query: String,
    ) -> Result<()> {
        ensure!(
            query.len() <= 256 && query.chars().count() <= 96,
            "Слишком длинное имя файла"
        );
        let mut state = self.conversation_files_port(selection)?;
        let number = state
            .begin
            .checked_add(1)
            .context("Граница сеанса файлов")?;
        state.reset(Some(selection))?;
        state.begin = number;
        state.enqueue(Job::Begin(Begin {
            number,
            target: selection.target,
            selection: selection.generation,
            query,
        }))
    }

    pub fn conversation_files_continue(
        &self,
        selection: ReadingSelection,
        cursor: &Cursor,
    ) -> Result<()> {
        let mut state = self.conversation_files_port(selection)?;
        let page = state
            .view
            .page
            .as_ref()
            .filter(|page| page.cursor == *cursor)
            .context("Страница изменилась")?;
        let job = match page.progress {
            Progress::Continue => state.step(true, false)?,
            Progress::Unavailable => state.step(page.retry_advance, true)?,
            _ => anyhow::bail!("Продолжение недоступно"),
        };
        state.enqueue(job)
    }

    pub fn conversation_files_retry(&self, selection: ReadingSelection) -> Result<()> {
        let mut state = self.conversation_files_port(selection)?;
        let job = state.retry.clone().context("Повтор недоступен")?;
        state.enqueue(job)
    }

    pub fn conversation_files_open(
        &self,
        selection: ReadingSelection,
        cursor: &Cursor,
        original: CardRef,
        reading: Option<u64>,
    ) -> Result<()> {
        let mut state = self.conversation_files_port(selection)?;
        ensure!(
            state
                .view
                .page
                .as_ref()
                .is_some_and(|page| page.cursor == *cursor
                    && page
                        .rows
                        .iter()
                        .any(|row| row.event == original.event
                            && row.attachment == original.attachment)),
            "Страница изменилась"
        );
        let export = state.export;
        state.enqueue(Job::Open {
            cursor: cursor.clone(),
            original,
            reading,
            refresh: false,
            export,
        })
    }

    pub fn conversation_files_back(&self, selection: ReadingSelection) -> Result<()> {
        let mut state = self.conversation_files_port(selection)?;
        ensure!(
            !matches!(
                state.next,
                Some(Job::Action { .. } | Job::ExportControl { .. })
            ),
            "Операция с файлом выполняется"
        );
        state.serial = state
            .serial
            .checked_add(1)
            .context("Граница сеанса файлов")?;
        state.next = None;
        state.view.pending = false;
        state.view.card = None;
        state.reading = None;
        state.export = None;
        state.retry = None;
        state.view.problem = None;
        state.tick = Some(Instant::now() + SCAN_TICK);
        Ok(())
    }

    pub fn conversation_files_action(
        &self,
        selection: ReadingSelection,
        cursor: &Cursor,
        original: CardRef,
        shown: conversation_files::CopyState,
        action: conversation_files::Action,
    ) -> Result<()> {
        let mut state = self.conversation_files_port(selection)?;
        check_shown(&state.view, cursor, &original, shown)?;
        let request = match &action {
            conversation_files::Action::Export { request, .. } => Some(*request),
            _ => None,
        };
        state.enqueue(Job::Action {
            cursor: cursor.clone(),
            original,
            shown,
            action,
        })?;
        if let Some(request) = request {
            state.export = Some(request);
        }
        Ok(())
    }

    pub fn conversation_files_export_control(
        &self,
        selection: ReadingSelection,
        cursor: &Cursor,
        original: CardRef,
        request: [u8; 32],
        action: conversation_files::ExportAction,
    ) -> Result<()> {
        let mut state = self.conversation_files_port(selection)?;
        ensure!(
            state
                .view
                .page
                .as_ref()
                .is_some_and(|page| page.cursor == *cursor)
                && state.export == Some(request)
                && state
                    .view
                    .card
                    .as_ref()
                    .is_some_and(|card| card.original.reference() == original
                        && card
                            .export
                            .as_ref()
                            .is_some_and(|status| status.request == request)),
            "Сохранение изменилось"
        );
        state.enqueue(Job::ExportControl {
            cursor: cursor.clone(),
            original,
            request,
            action,
        })
    }

    pub fn conversation_files_image(
        &self,
        selection: ReadingSelection,
        cursor: &Cursor,
        original: &CardRef,
        shown: conversation_files::CopyState,
    ) -> Result<ImageAccess> {
        use conversation_files::{CopyState, Transfer};
        use kilogram_runtime_ipc::account3::preview::{Source, Target};
        use kilogram_runtime_ipc::ordered2::id;
        let state = self.conversation_files_port(selection)?;
        let card = check_shown(&state.view, cursor, original, shown)?;
        let CopyState::Known {
            object,
            revision,
            state: Transfer::Local | Transfer::Verified,
            ..
        } = shown
        else {
            anyhow::bail!("Проверенная копия недоступна");
        };
        let target = match cursor.target {
            kilogram_state::indexed_dialog::reading::Target::Direct(reference) => Target::Direct {
                relationship: reference.relationship,
                context: reference.context,
            },
            kilogram_state::indexed_dialog::reading::Target::Room(group) => Target::Room {
                group,
                head: card.head.context("Состав комнаты недоступен")?,
            },
        };
        drop(state);
        self.image_access(Source {
            target,
            object,
            revision,
            event: id(&original.event)?,
            attachment: id(&original.attachment)?,
        })
    }
}

fn check_shown<'a>(
    view: &'a ConversationFilesView,
    cursor: &Cursor,
    original: &CardRef,
    shown: conversation_files::CopyState,
) -> Result<&'a Card> {
    ensure!(
        view.page
            .as_ref()
            .is_some_and(|page| page.cursor == *cursor),
        "Страница изменилась"
    );
    view.card
        .as_deref()
        .filter(|card| {
            card.original.event == original.event
                && card.original.attachment == original.attachment
                && card.copy == shown
        })
        .context("Карточка изменилась")
}

impl Port {
    pub(in crate::peer_chat) fn conversation_files_work(
        &self,
        now: Instant,
    ) -> Option<((u64, u64), Job)> {
        let mut state = self.conversation_files.lock().ok()?;
        let serial = (state.generation, state.serial);
        if let Some(cursor) = state.retired.take() {
            return Some((serial, Job::Cancel(cursor)));
        }
        if let Some(job) = state.next.take() {
            return Some((serial, job));
        }
        if !state.visible
            || state.halted
            || state.view.pending
            || state.retry.is_some()
            || !state.tick.is_some_and(|tick| now >= tick)
        {
            return None;
        }
        let page = state.view.page.as_ref()?;
        let job = if let Some(card) = &state.view.card {
            Job::Open {
                cursor: page.cursor.clone(),
                original: card.original.reference(),
                reading: state.reading,
                refresh: true,
                export: state.export,
            }
        } else if page.progress == Progress::Scanning {
            state.step(false, false).ok()?
        } else {
            return None;
        };
        state.view.pending = true;
        Some((serial, job))
    }

    pub(in crate::peer_chat) fn conversation_files_finish(
        &self,
        serial: (u64, u64),
        job: &Job,
        reply: Result<Reply>,
    ) {
        let Ok(mut state) = self.conversation_files.lock() else {
            return;
        };
        if matches!(job, Job::Cancel(_)) {
            return;
        }
        if (state.generation, state.serial) != serial {
            if let (Job::Begin(_), Ok(Reply::Page(orphan))) = (job, reply) {
                state.retired = Some(orphan.cursor);
            }
            return;
        }
        state.view.pending = false;
        state.tick = Some(Instant::now() + SCAN_TICK);
        match reply {
            Ok(Reply::Page(page)) => {
                state.halted = false;
                state.view.page = Some(Arc::new(page));
                state.view.problem = None;
            }
            Ok(Reply::Card(card)) => {
                state.halted = false;
                state.reading = match job {
                    Job::Open { reading, .. } => *reading,
                    _ => None,
                };
                state.view.card = Some(Arc::new(card));
                state.view.problem = None;
                state.tick = Some(Instant::now() + CARD_TICK);
            }
            Ok(Reply::Done) => {
                if matches!(
                    job,
                    Job::ExportControl {
                        action: conversation_files::ExportAction::Keep
                            | conversation_files::ExportAction::Dismiss,
                        ..
                    }
                ) {
                    state.export = None;
                }
            }
            Err(error) => {
                if matches!(job, Job::Begin(_) | Job::Step(_))
                    && error
                        .downcast_ref::<kilogram_runtime_ipc::account3::AccountCommandRefusal>()
                        .is_none()
                {
                    state.retry = Some(job.clone());
                }
                if matches!(
                    job,
                    Job::Begin(_) | Job::Step(_) | Job::Open { refresh: true, .. }
                ) {
                    state.halted = true;
                }
                // Preserve independently healthy original identity under an unavailable
                // live projection, but do not offer actions with previous copy authority.
                if matches!(job, Job::Open { refresh: true, .. }) {
                    if let Some(card) = &mut state.view.card {
                        let card = Arc::make_mut(card);
                        card.copy = conversation_files::CopyState::Unavailable;
                        card.message = None;
                    }
                    state.tick = Some(Instant::now() + CARD_TICK);
                }
                if let Job::Action {
                    action: conversation_files::Action::Export { .. },
                    ..
                } = job
                    && error
                        .downcast_ref::<kilogram_runtime_ipc::account3::AccountCommandRefusal>()
                        .is_some()
                {
                    state.export = None;
                }
                state.view.problem = Some(error.to_string());
            }
        }
        drop(state);
        (self.repaint)();
    }
}
