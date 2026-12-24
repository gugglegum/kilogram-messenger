//! A bounded view of retained attachment originals in one local conversation.
use super::{db, owner::Owner2};
use anyhow::{Context, Result, ensure};
use db::groups::{Application, History, HistoryOrigin, Phase, Position, Record};
use db::reading::{Point, Target};
use kilogram_first_dialog::artifact::hex;
use kilogram_protocol::{
    channels_v1::Kind, group_files_v1::FileEvent, groups_v1::Head, ordered_dialog_v2::Id,
};
use kilogram_runtime_ipc::ordered2::id;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const PER_STEP: usize = 4;
const PER_PORTION: u64 = 256;
const PER_PAGE: usize = 16;
const MAX_REPLY: usize = 16 * 1024;
const IDLE: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Begin {
    pub number: u64,
    pub target: Target,
    pub selection: u64,
    pub query: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    pub instance: Id,
    pub token: Id,
    pub target: Target,
    pub selection: u64,
    pub begin: u64,
    pub page: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub cursor: Cursor,
    pub sequence: u64,
    pub advance: bool,
    pub retry: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Progress {
    Scanning,
    Continue,
    Complete,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum Direction {
    Own,
    Incoming,
    Unknown,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Original {
    pub event: String,
    pub attachment: String,
    pub name: String,
    pub size: u64,
    pub direction: Direction,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub cursor: Cursor,
    pub sequence: u64,
    pub scanned: u64,
    pub total: u64,
    pub partial: bool,
    pub changed: bool,
    pub progress: Progress,
    pub retry_advance: bool,
    pub rows: Vec<Original>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct CardRef {
    pub event: String,
    pub attachment: String,
}

impl Original {
    pub fn reference(&self) -> CardRef {
        CardRef {
            event: self.event.clone(),
            attachment: self.attachment.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum Transfer {
    Local,
    Verified,
    Downloading,
    Paused,
    Blocked,
    Retiring,
    Cleanup,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum CopyState {
    Missing {
        downloadable: bool,
    },
    Known {
        object: Id,
        revision: u64,
        state: Transfer,
        downloadable: bool,
    },
    Unavailable,
    Retiring,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Card {
    pub original: Original,
    pub copy: CopyState,
    pub downloaded: Option<u64>,
    pub head: Option<Head>,
    pub message: Option<Point>,
    pub export: Option<ExportStatus>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExportStatus {
    pub request: Id,
    pub state: String,
    pub acknowledge: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ExportAction {
    Cancel,
    Keep,
    Dismiss,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Action {
    Download {
        paused: bool,
    },
    Export {
        request: Id,
        path: String,
        conflict: Option<Id>,
    },
    Retire,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "work", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Work {
    Instance,
    Begin {
        request: Begin,
        instance: Id,
    },
    Status {
        request: Begin,
        instance: Id,
    },
    Step {
        request: Step,
    },
    Cancel {
        cursor: Cursor,
    },
    Open {
        cursor: Cursor,
        original: CardRef,
        reading: Option<u64>,
        refresh: bool,
        export: Option<Id>,
    },
    Action {
        cursor: Cursor,
        original: CardRef,
        shown: CopyState,
        action: Action,
    },
    ExportControl {
        cursor: Cursor,
        original: CardRef,
        request: Id,
        action: ExportAction,
    },
}

enum Slice {
    Direct {
        ordinal: u8,
        role: u8,
        view: Id,
        frontiers: [u64; 2],
        cursor: db::HistoryCursor,
    },
    Room {
        head: Head,
        phase: Phase,
        kind: Kind,
        positions: Vec<Position>,
    },
}

#[derive(Default)]
pub(super) struct FilesState {
    last_begin: Option<Begin>,
    active: Option<Session>,
}

impl FilesState {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.active.as_ref().map(|session| session.deadline)
    }

    pub(super) fn expire(&mut self, now: Instant) {
        if self
            .active
            .as_ref()
            .is_some_and(|session| now >= session.deadline)
        {
            self.active = None;
        }
    }
}

struct Session {
    slice: Slice,
    filter: String,
    points: Vec<Point>,
    page: Page,
    portion_start: u64,
    last_step: Option<Step>,
    export: Option<ExportIntent>,
    deadline: Instant,
    #[cfg(test)]
    fail_read: bool,
    #[cfg(test)]
    fail_copy: bool,
}

struct ExportIntent {
    original: CardRef,
    request: Id,
    object: Id,
    path: String,
}

enum Current {
    Direct { changed: bool },
    Room { record: Record, changed: bool },
}

impl Current {
    fn changed(&self) -> bool {
        match self {
            Self::Direct { changed } | Self::Room { changed, .. } => *changed,
        }
    }
}

impl Owner2 {
    pub(super) fn conversation_files(&mut self, instance: Id, work: Work) -> Result<Value> {
        ensure!(
            !self.repository.requires_reopen() && !self.stop.load(Ordering::Acquire),
            "Локальная история недоступна"
        );
        let mut files = std::mem::take(&mut self.conversation_files);
        files.expire(Instant::now());
        let reply = files.dispatch(self, instance, work);
        self.conversation_files = files;
        reply
    }

    #[cfg(test)]
    pub(super) fn conversation_files_faults(&mut self, read: bool, copy: bool) {
        if let Some(session) = self.conversation_files.active.as_mut() {
            session.fail_read = read;
            session.fail_copy = copy;
        }
    }

    fn conversation_direct_copy(
        &mut self,
        ordinal: u8,
        entry: &Original,
        event: Id,
        attachment: Id,
    ) -> Result<(CopyState, Option<u64>)> {
        use db::AttachmentState as State;
        let downloadable = entry.direction == Direction::Incoming
            && self
                .snapshot(ordinal)
                .ok()
                .and_then(|snapshot| {
                    self.current(&snapshot, super::now().ok()?)
                        .ok()
                        .map(|current| self.current_file_feature(&snapshot, &current).is_ok())
                })
                .unwrap_or(false);
        let copies = self.repository.attachment_copies()?;
        let mut matched = None;
        let mut retiring = false;
        for copy in copies.into_iter().filter(|copy| copy.context == ordinal) {
            let (linked, state, downloaded) = match &copy.state {
                State::Outgoing { request } => (
                    self.repository
                        .request_body(ordinal, *request)?
                        .and_then(|(outcome, _)| outcome.event),
                    Transfer::Local,
                    Some(entry.size),
                ),
                State::Downloading {
                    event,
                    paused,
                    chunks,
                    ..
                } => (
                    Some(*event),
                    if *paused {
                        Transfer::Paused
                    } else {
                        Transfer::Downloading
                    },
                    Some(estimated_bytes(chunks, entry.size)),
                ),
                State::Verified { event } => (Some(*event), Transfer::Verified, Some(entry.size)),
                State::DownloadBlocked { event, chunks, .. } => (
                    Some(*event),
                    Transfer::Blocked,
                    Some(estimated_bytes(chunks, entry.size)),
                ),
                State::Retiring => {
                    retiring |= copy.attachment == attachment;
                    continue;
                }
                _ => continue,
            };
            if linked == Some(event) {
                ensure!(
                    copy.attachment == attachment && copy.size == entry.size && matched.is_none(),
                    "Копия не соответствует оригиналу"
                );
                matched = Some((
                    CopyState::Known {
                        object: copy.object,
                        revision: copy.revision,
                        state,
                        downloadable,
                    },
                    downloaded,
                ));
            }
        }
        if retiring {
            ensure!(matched.is_none(), "Состояние локальной копии недоступно");
            Ok((CopyState::Retiring, None))
        } else {
            Ok(matched.unwrap_or((CopyState::Missing { downloadable }, None)))
        }
    }

    fn conversation_room_copy(
        &self,
        record: &Record,
        event: Id,
        attachment: Id,
    ) -> Result<(CopyState, Option<u64>)> {
        let copies = self.repository.group_file_copies()?;
        let mut exact = copies
            .iter()
            .filter(|copy| copy.scope.group == record.id() && copy.state.event() == Some(event));
        let copy = exact.next();
        ensure!(
            exact.next().is_none() && copy.is_none_or(|copy| copy.attachment == attachment),
            "Копия не соответствует оригиналу"
        );
        let card = self.group_file_card(record, event, &copies)?;
        let downloadable = card["can_download"]
            .as_bool()
            .context("Карточка недоступна")?;
        let Some(copy) = copy else {
            return Ok((CopyState::Missing { downloadable }, None));
        };
        let state = match card["status"].as_str() {
            Some("local") => Transfer::Local,
            Some("verified") => Transfer::Verified,
            Some("downloading") => Transfer::Downloading,
            Some("paused") => Transfer::Paused,
            Some("retiring") => Transfer::Retiring,
            Some("cleanup")
                if matches!(copy.state, db::group_attachments::State::Retiring { .. }) =>
            {
                Transfer::Cleanup
            }
            Some("blocked" | "unavailable" | "integrity" | "cleanup" | "storage") => {
                Transfer::Blocked
            }
            _ => anyhow::bail!("Карточка недоступна"),
        };
        Ok((
            CopyState::Known {
                object: copy.object,
                revision: copy.revision,
                state,
                downloadable,
            },
            card["downloaded"].as_u64(),
        ))
    }
}

impl FilesState {
    fn dispatch(&mut self, owner: &mut Owner2, instance: Id, work: Work) -> Result<Value> {
        match work {
            Work::Instance => Ok(serde_json::to_value(instance)?),
            Work::Begin {
                request,
                instance: expected,
            } => {
                ensure!(
                    expected == instance && request.number != 0,
                    "Экземпляр аккаунта изменился"
                );
                if self.last_begin.as_ref() == Some(&request) {
                    return self.status(&request);
                }
                ensure!(
                    self.last_begin
                        .as_ref()
                        .is_none_or(|last| request.number > last.number),
                    "Сеанс файлов изменился"
                );
                let filter = filename_filter(&request.query)?;
                self.last_begin = Some(request.clone());
                self.active = None;
                let session = Session::begin(owner, instance, &request, filter)?;
                let reply = encode_page(&session.page)?;
                self.active = Some(session);
                Ok(reply)
            }
            Work::Status {
                request,
                instance: expected,
            } => {
                ensure!(expected == instance, "Экземпляр аккаунта изменился");
                self.status(&request)
            }
            Work::Cancel { cursor } => {
                if self
                    .active
                    .as_ref()
                    .is_some_and(|session| same_session(&session.page.cursor, &cursor))
                {
                    self.active = None;
                }
                Ok(Value::Null)
            }
            Work::Step { request } => {
                let session = self.session(&request.cursor)?;
                if session.last_step.as_ref() == Some(&request) {
                    return encode_page(&session.page);
                }
                session.step(owner, request)
            }
            Work::Open {
                cursor,
                original,
                reading,
                refresh,
                export,
            } => {
                let session = self.session(&cursor)?;
                let current = session.current(owner)?;
                let (shown, point) = session.original(owner, &current, &cursor, &original)?;
                if let Some(binding) = reading {
                    owner
                        .repository
                        .reading_point(cursor.target, binding, point)?;
                }
                let (copy, downloaded) = session
                    .copy(owner, &current, &shown)
                    .unwrap_or((CopyState::Unavailable, None));
                let export = export
                    .filter(|request| {
                        session.export.as_ref().is_some_and(|export| {
                            export.request == *request && export.original == original
                        })
                    })
                    .map(|request| session.export_status(owner, &current, request))
                    .transpose()?;
                if !refresh {
                    session.deadline = Instant::now() + IDLE;
                }
                Ok(serde_json::to_value(Card {
                    original: shown,
                    copy,
                    downloaded,
                    head: match &current {
                        Current::Room { record, .. } => Some(record.head),
                        _ => None,
                    },
                    message: reading.map(|_| point),
                    export,
                })?)
            }
            Work::Action {
                cursor,
                original,
                shown,
                action,
            } => {
                let session = self.session(&cursor)?;
                let current = session.current(owner)?;
                let (entry, _) = session.original(owner, &current, &cursor, &original)?;
                let (state, _) = session.copy(owner, &current, &entry)?;
                ensure!(state == shown, "Состояние локальной копии изменилось");
                let export = session.export_intent(&original, state, &action)?;
                let reply = session.action(owner, &current, id(&entry.event)?, state, action);
                if let Some(export) = export
                    && (reply.is_ok()
                        || session
                            .export_status(owner, &current, export.request)
                            .is_ok_and(|status| status.state != "absent"))
                {
                    session.export = Some(export);
                }
                reply?;
                session.deadline = Instant::now() + IDLE;
                Ok(json!({"accepted": true}))
            }
            Work::ExportControl {
                cursor,
                original,
                request,
                action,
            } => {
                let session = self.session(&cursor)?;
                let current = session.current(owner)?;
                session.original(owner, &current, &cursor, &original)?;
                ensure!(
                    session.export.as_ref().is_some_and(
                        |export| export.request == request && export.original == original
                    ),
                    "Сохранение изменилось"
                );
                session.export_control(owner, &current, request, action)?;
                if action != ExportAction::Cancel {
                    session.export = None;
                }
                Ok(json!({"accepted": true}))
            }
        }
    }

    fn status(&self, request: &Begin) -> Result<Value> {
        ensure!(
            self.last_begin.as_ref() == Some(request),
            "Сеанс файлов изменился"
        );
        let session = self
            .active
            .as_ref()
            .context("Сеанс файлов завершён. Обновите список")?;
        encode_page(&session.page)
    }

    fn session(&mut self, cursor: &Cursor) -> Result<&mut Session> {
        self.active
            .as_mut()
            .filter(|session| same_session(&session.page.cursor, cursor))
            .context("Сеанс файлов завершён. Обновите список")
    }
}

fn same_session(active: &Cursor, request: &Cursor) -> bool {
    active.instance == request.instance
        && active.token == request.token
        && active.target == request.target
        && active.selection == request.selection
        && active.begin == request.begin
}

impl Session {
    fn begin(owner: &mut Owner2, instance: Id, request: &Begin, filter: String) -> Result<Self> {
        let (slice, total, partial) = match request.target {
            Target::Direct(reference) => {
                let ordinal = owner.repository.resolve_context(reference)?.ordinal();
                let start = owner.repository.history_start(ordinal)?;
                let role = owner.repository.snapshot(ordinal)?.head.role;
                let total = start
                    .frontiers
                    .into_iter()
                    .try_fold(0_u64, |sum, end| sum.checked_add(end.checked_sub(1)?))
                    .context("Граница истории")?;
                (
                    Slice::Direct {
                        ordinal,
                        role,
                        view: start.view,
                        frontiers: start.frontiers,
                        cursor: start.cursor,
                    },
                    total,
                    false,
                )
            }
            Target::Room(room) => {
                let record = owner
                    .repository
                    .group_record(room)?
                    .context("История недоступна")?;
                ensure!(record.phase != Phase::Retiring, "Идёт удаление архива");
                let kind = record.kind()?;
                let partial = !record.gaps.is_empty() || room_skipped(owner, room, kind)?;
                let total = record.events.len() as u64;
                let positions: Vec<_> = record.events.iter().copied().collect();
                ensure!(
                    positions.len() <= db::groups::HISTORY_LIMIT,
                    "Граница истории"
                );
                (
                    Slice::Room {
                        head: record.head,
                        phase: record.phase,
                        kind,
                        positions,
                    },
                    total,
                    partial,
                )
            }
        };
        Ok(Self {
            slice,
            filter,
            points: Vec::new(),
            page: Page {
                cursor: Cursor {
                    instance,
                    token: super::shared_admin::random()?,
                    target: request.target,
                    selection: request.selection,
                    begin: request.number,
                    page: 1,
                },
                sequence: 0,
                scanned: 0,
                total,
                partial,
                changed: false,
                retry_advance: false,
                rows: Vec::new(),
                progress: if total == 0 {
                    Progress::Complete
                } else {
                    Progress::Scanning
                },
            },
            portion_start: 0,
            last_step: None,
            export: None,
            deadline: Instant::now() + IDLE,
            #[cfg(test)]
            fail_read: false,
            #[cfg(test)]
            fail_copy: false,
        })
    }

    fn current(&self, owner: &mut Owner2) -> Result<Current> {
        match (self.page.cursor.target, &self.slice) {
            (
                Target::Direct(reference),
                Slice::Direct {
                    ordinal,
                    view,
                    frontiers,
                    ..
                },
            ) => {
                ensure!(
                    owner.repository.resolve_context(reference)?.ordinal() == *ordinal,
                    "Переписка изменилась"
                );
                let now = owner.repository.history_position(*ordinal, None)?;
                ensure!(
                    now.view == *view
                        && now
                            .frontiers
                            .into_iter()
                            .zip(*frontiers)
                            .all(|(a, b)| a >= b),
                    "История изменилась. Обновите список"
                );
                Ok(Current::Direct {
                    changed: now.frontiers != *frontiers,
                })
            }
            (
                Target::Room(room),
                Slice::Room {
                    head,
                    phase,
                    kind,
                    positions,
                },
            ) => {
                let record = owner.group_record_exact(room, *head)?;
                ensure!(
                    record.phase == *phase && record.kind()? == *kind,
                    "Переписка изменилась"
                );
                let changed = record.events.len() != positions.len()
                    || self.page.partial
                        != (!record.gaps.is_empty() || room_skipped(owner, room, *kind)?);
                Ok(Current::Room { record, changed })
            }
            _ => anyhow::bail!("Переписка изменилась"),
        }
    }

    fn step(&mut self, owner: &mut Owner2, request: Step) -> Result<Value> {
        ensure!(
            request.cursor == self.page.cursor
                && self.page.sequence.checked_add(1) == Some(request.sequence),
            "Страница файлов изменилась"
        );
        let expected = match self.page.progress {
            Progress::Scanning => (false, false),
            Progress::Continue => (true, false),
            Progress::Unavailable => (self.page.retry_advance, true),
            Progress::Complete => anyhow::bail!("Срез уже прочитан"),
        };
        ensure!(
            (request.advance, request.retry) == expected,
            "Продолжение списка изменилось"
        );
        let current = self.current(owner)?;
        let mut page = self.page.clone();
        page.sequence = request.sequence;
        page.changed |= current.changed();
        let start = if request.advance {
            page.scanned
        } else {
            self.portion_start
        };
        let mut points = if request.advance {
            Vec::new()
        } else {
            self.points.clone()
        };
        let available = if request.advance {
            PER_PAGE
        } else {
            PER_PAGE - page.rows.len()
        };
        let count = PER_STEP
            .min(available)
            .min(usize::try_from(PER_PORTION - (page.scanned - start))?)
            .min(usize::try_from(
                (page.total - page.scanned).min(PER_STEP as u64),
            )?);
        ensure!(count != 0, "Граница списка файлов");
        let batch = self
            .scan(owner, &current, count)
            .and_then(|(read, hits, direct)| {
                if request.advance {
                    page.cursor.page = page
                        .cursor
                        .page
                        .checked_add(1)
                        .context("Граница списка файлов")?;
                    page.rows.clear();
                }
                page.scanned = page
                    .scanned
                    .checked_add(read as u64)
                    .context("Граница истории")?;
                for (hit, point) in hits {
                    page.rows.push(hit);
                    points.push(point);
                }
                page.retry_advance = false;
                page.progress = if page.scanned == page.total {
                    Progress::Complete
                } else if page.rows.len() == PER_PAGE || page.scanned - start == PER_PORTION {
                    Progress::Continue
                } else {
                    Progress::Scanning
                };
                Ok((encode_page(&page)?, direct))
            });
        let reply = match batch {
            Ok((reply, direct)) => {
                self.page = page;
                self.points = points;
                self.portion_start = start;
                if let (Slice::Direct { cursor, .. }, Some(next)) = (&mut self.slice, direct) {
                    *cursor = next;
                }
                reply
            }
            Err(_) => {
                let mut failed = self.page.clone();
                failed.sequence = request.sequence;
                failed.progress = Progress::Unavailable;
                failed.retry_advance = request.advance;
                let reply = encode_page(&failed)?;
                self.page = failed;
                reply
            }
        };
        self.last_step = Some(request);
        self.deadline = Instant::now() + IDLE;
        Ok(reply)
    }

    fn scan(
        &self,
        owner: &mut Owner2,
        current: &Current,
        limit: usize,
    ) -> Result<(usize, Vec<(Original, Point)>, Option<db::HistoryCursor>)> {
        #[cfg(test)]
        ensure!(!self.fail_read, "Controlled history read failure");
        let mut hits = Vec::new();
        match (&self.slice, current) {
            (
                Slice::Direct {
                    ordinal,
                    role,
                    view,
                    cursor,
                    ..
                },
                Current::Direct { .. },
            ) => {
                let chunk = owner.repository.history(*ordinal, Some(cursor), limit)?;
                let read = chunk.items.len();
                ensure!(
                    read != 0
                        && read <= limit
                        && chunk.cursor != *cursor
                        && chunk.view == *view
                        && chunk.finished == (self.page.scanned + read as u64 == self.page.total),
                    "Локальный срез недоступен"
                );
                for row in &chunk.items {
                    if let Some(entry) = direct_original(row, *role)
                        .filter(|entry| matches_name(entry, &self.filter))
                    {
                        let point = chunk
                            .reading_points
                            .iter()
                            .find(|point| point.event == row.id)
                            .context("Позиция файла недоступна")?;
                        hits.push((entry, Point::Direct(*point)));
                    }
                }
                Ok((read, hits, Some(chunk.cursor)))
            }
            (
                Slice::Room {
                    positions, kind, ..
                },
                Current::Room { record, .. },
            ) => {
                let first = usize::try_from(self.page.scanned)?;
                let positions = positions
                    .get(first..first + limit)
                    .context("Граница истории")?;
                let ids: Vec<_> = positions.iter().map(|position| position.event).collect();
                let rows = owner.repository.group_history(record.id(), &ids)?;
                ensure!(rows.len() == positions.len(), "Локальный срез недоступен");
                for (&position, (row, origin)) in positions.iter().zip(rows) {
                    if let Some(entry) = room_original(owner, record, *kind, position, row, origin)?
                        .filter(|entry| matches_name(entry, &self.filter))
                    {
                        hits.push((entry, Point::Room(position)));
                    }
                }
                Ok((positions.len(), hits, None))
            }
            _ => anyhow::bail!("Переписка изменилась"),
        }
    }

    fn original(
        &self,
        owner: &mut Owner2,
        current: &Current,
        cursor: &Cursor,
        reference: &CardRef,
    ) -> Result<(Original, Point)> {
        ensure!(self.page.cursor == *cursor, "Страница файлов изменилась");
        let (index, shown) = self
            .page
            .rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.event == reference.event && row.attachment == reference.attachment)
            .context("Оригинал отсутствует на показанной странице")?;
        let point = self.points[index];
        let actual = match (&self.slice, current, point) {
            (Slice::Direct { ordinal, role, .. }, Current::Direct { .. }, Point::Direct(point)) => {
                let row = owner
                    .repository
                    .history_point(*ordinal, point.event)?
                    .context("Оригинал недоступен")?;
                ensure!(
                    row.role == point.role && row.ordinal == point.before[usize::from(point.role)],
                    "Позиция изменилась"
                );
                direct_original(&row, *role)
            }
            (Slice::Room { kind, .. }, Current::Room { record, .. }, Point::Room(position)) => {
                let (row, origin) = owner
                    .repository
                    .group_history(record.id(), &[position.event])?
                    .pop()
                    .context("Оригинал недоступен")?;
                room_original(owner, record, *kind, position, row, origin)?
            }
            _ => None,
        };
        let actual = actual
            .filter(|entry| entry == shown)
            .context("Оригинал изменился")?;
        Ok((actual, point))
    }

    fn copy(
        &self,
        owner: &mut Owner2,
        current: &Current,
        entry: &Original,
    ) -> Result<(CopyState, Option<u64>)> {
        #[cfg(test)]
        ensure!(!self.fail_copy, "Controlled copy catalogue read failure");
        let event = id(&entry.event)?;
        let attachment = id(&entry.attachment)?;
        match (&self.slice, current) {
            (Slice::Direct { ordinal, .. }, Current::Direct { .. }) => {
                owner.conversation_direct_copy(*ordinal, entry, event, attachment)
            }
            (Slice::Room { .. }, Current::Room { record, .. }) => {
                owner.conversation_room_copy(record, event, attachment)
            }
            _ => anyhow::bail!("Переписка изменилась"),
        }
    }

    fn action(
        &self,
        owner: &mut Owner2,
        current: &Current,
        event: Id,
        copy: CopyState,
        action: Action,
    ) -> Result<()> {
        match (&self.slice, current, action) {
            (
                Slice::Direct { ordinal, .. },
                Current::Direct { .. },
                Action::Download { paused },
            ) => {
                download_revision(copy, paused)?;
                owner.download_file(*ordinal, event, paused)
            }
            (_, Current::Room { record, .. }, Action::Download { paused }) => {
                let revision = download_revision(copy, paused)?;
                owner.download_group_file(record.id(), record.head, event, revision, paused)
            }
            (
                Slice::Direct { ordinal, .. },
                Current::Direct { .. },
                Action::Export {
                    request,
                    path,
                    conflict,
                },
            ) => {
                export_copy(copy, &path)?;
                owner.export_file(*ordinal, request, event, path, conflict.is_some(), conflict)?;
                Ok(())
            }
            (
                _,
                Current::Room { record, .. },
                Action::Export {
                    request,
                    path,
                    conflict,
                },
            ) => {
                let (object, revision) = export_copy(copy, &path)?;
                owner.export_group_file(
                    record.id(),
                    event,
                    object,
                    revision,
                    request,
                    path,
                    conflict,
                )?;
                Ok(())
            }
            (Slice::Direct { ordinal, .. }, Current::Direct { .. }, Action::Retire) => {
                let (object, revision) = retire_copy(copy)?;
                owner.retire_file(*ordinal, object, revision)
            }
            (_, Current::Room { record, .. }, Action::Retire) => {
                let (object, revision) = retire_copy(copy)?;
                owner.retire_group_file(record.id(), object, revision)
            }
            _ => anyhow::bail!("Переписка изменилась"),
        }
    }

    fn export_status(
        &self,
        owner: &Owner2,
        current: &Current,
        request: Id,
    ) -> Result<ExportStatus> {
        let (state, acknowledge) = match (&self.slice, current) {
            (Slice::Direct { ordinal, .. }, Current::Direct { .. }) => {
                owner.file_export_status(*ordinal, request)?
            }
            (_, Current::Room { record, .. }) => owner.group_export_status(record.id(), request)?,
            _ => anyhow::bail!("Переписка изменилась"),
        };
        Ok(ExportStatus {
            request,
            state: state.into(),
            acknowledge,
        })
    }

    fn export_intent(
        &self,
        original: &CardRef,
        copy: CopyState,
        action: &Action,
    ) -> Result<Option<ExportIntent>> {
        let Action::Export {
            request,
            path,
            conflict,
        } = action
        else {
            return Ok(None);
        };
        let (object, _) = export_copy(copy, path)?;
        if let Some(conflict) = conflict {
            ensure!(
                *conflict != *request
                    && self
                        .export
                        .as_ref()
                        .is_some_and(|export| export.request == *conflict
                            && export.object == object
                            && export.original == *original
                            && export.path == *path),
                "Подтверждённый путь или копия изменились"
            );
        } else {
            ensure!(
                self.export.is_none(),
                "Сначала проверьте предыдущий результат сохранения"
            );
        }
        Ok(Some(ExportIntent {
            original: original.clone(),
            request: *request,
            object,
            path: path.clone(),
        }))
    }

    fn export_control(
        &self,
        owner: &mut Owner2,
        current: &Current,
        request: Id,
        action: ExportAction,
    ) -> Result<()> {
        let status = self.export_status(owner, current, request)?;
        let allowed = match action {
            ExportAction::Cancel => status.state == "writing",
            ExportAction::Keep => status.state == "conflict",
            ExportAction::Dismiss => status.acknowledge,
        };
        ensure!(allowed, "Состояние сохранения изменилось");
        match (&self.slice, current, action) {
            (Slice::Direct { ordinal, .. }, Current::Direct { .. }, ExportAction::Cancel) => {
                owner.cancel_file_export(*ordinal, request)
            }
            (_, Current::Room { .. }, ExportAction::Cancel) => owner.cancel_export(request),
            (Slice::Direct { ordinal, .. }, Current::Direct { .. }, _) => {
                owner.acknowledge_file_export(*ordinal, request, false)
            }
            (_, Current::Room { record, .. }, _) => {
                owner.acknowledge_group_export(record.id(), request, false)
            }
            _ => anyhow::bail!("Переписка изменилась"),
        }
    }
}

fn room_skipped(owner: &Owner2, id: Id, kind: Kind) -> Result<bool> {
    Ok(kind == Kind::Channel
        && owner
            .repository
            .channel_state(id)?
            .context("История канала недоступна")?
            .skipped
            != 0)
}

fn direct_original(row: &db::HistoryRow, role: u8) -> Option<Original> {
    let file = row.attachment.as_ref().filter(|_| !row.revision)?;
    Some(Original {
        event: hex(&row.id),
        attachment: hex(&file.attachment),
        name: file.name.clone(),
        size: file.size,
        direction: if row.role == role {
            Direction::Own
        } else {
            Direction::Incoming
        },
    })
}

fn room_original(
    owner: &Owner2,
    record: &Record,
    kind: Kind,
    position: Position,
    row: History,
    origin: HistoryOrigin,
) -> Result<Option<Original>> {
    let header = row.event.header();
    ensure!(
        record.events.binary_search(&position).is_ok()
            && header.group == record.id()
            && header.head.epoch == position.epoch
            && row.height == position.height
            && row.event.id()? == position.event
            && !row.waiting,
        "Позиция файла недоступна"
    );
    let Application::File(event) = row.event else {
        return Ok(None);
    };
    let (_, descriptor) = owner.group_file_descriptor(record.id(), position.event)?;
    match kind {
        Kind::Channel => FileEvent::verify_channel(
            &event,
            event.data.scope.origin,
            descriptor.scope,
            &descriptor,
        )?,
        Kind::Group => FileEvent::verify(&event, descriptor.scope, &descriptor)?,
    }
    Ok(Some(Original {
        event: hex(&position.event),
        attachment: hex(&descriptor.attachment_id),
        name: descriptor.metadata.name().to_owned(),
        size: descriptor.metadata.size(),
        direction: match origin {
            HistoryOrigin::Own => Direction::Own,
            HistoryOrigin::Incoming => Direction::Incoming,
            HistoryOrigin::Unknown => Direction::Unknown,
        },
    }))
}

fn filename_filter(query: &str) -> Result<String> {
    ensure!(
        query.len() <= 256 && query.chars().count() <= 96,
        "Слишком длинное имя файла"
    );
    let query = query.trim();
    ensure!(
        !query.chars().any(char::is_control),
        "Введите имя в одну строку"
    );
    Ok(query.chars().flat_map(char::to_lowercase).collect())
}

fn matches_name(entry: &Original, filter: &str) -> bool {
    filter.is_empty() || entry.name.to_lowercase().contains(filter)
}

fn encode_page(page: &Page) -> Result<Value> {
    let reply = serde_json::to_value(page)?;
    ensure!(
        serde_json::to_vec(&reply)?.len() <= MAX_REPLY,
        "Предел ответа файлов"
    );
    Ok(reply)
}

fn download_revision(copy: CopyState, paused: bool) -> Result<Option<u64>> {
    match copy {
        CopyState::Missing { downloadable: true } if !paused => Ok(None),
        CopyState::Known {
            revision,
            state: Transfer::Downloading | Transfer::Paused | Transfer::Blocked,
            downloadable,
            ..
        } if paused || downloadable => Ok(Some(revision)),
        _ => anyhow::bail!("Скачивание недоступно"),
    }
}

fn export_copy(copy: CopyState, path: &str) -> Result<(Id, u64)> {
    ensure!(
        !path.is_empty() && path.len() <= 4096,
        "Путь назначения недоступен"
    );
    match copy {
        CopyState::Known {
            object,
            revision,
            state: Transfer::Local | Transfer::Verified,
            ..
        } => Ok((object, revision)),
        _ => anyhow::bail!("Локальная копия недоступна"),
    }
}

fn retire_copy(copy: CopyState) -> Result<(Id, u64)> {
    match copy {
        CopyState::Known {
            object,
            revision,
            state,
            ..
        } if state != Transfer::Retiring => Ok((object, revision)),
        _ => anyhow::bail!("Локальная копия недоступна"),
    }
}

fn estimated_bytes(chunks: &[u64; 8], size: u64) -> u64 {
    let chunk = kilogram_protocol::attachments_v1::CHUNK_SIZE as u64;
    let full = chunks
        .iter()
        .map(|word| u64::from(word.count_ones()))
        .sum::<u64>()
        * chunk;
    if size == 0 {
        return 0;
    }
    let last = (size - 1) / chunk;
    if last < 512 && chunks[last as usize / 64] & (1 << (last % 64)) != 0 {
        full.saturating_sub(chunk - ((size - 1) % chunk + 1))
            .min(size)
    } else {
        full.min(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_files_maximum_valid_names_and_room_snapshot_are_bounded() -> Result<()> {
        use kilogram_protocol::attachments_v1::FileMetadata;
        let name = "Я".repeat(112) + &"\"".repeat(16);
        FileMetadata::new(name.clone(), 128 * 1024 * 1024)?;
        let cursor = Cursor {
            instance: [255; 32],
            token: [255; 32],
            target: Target::Room([255; 32]),
            selection: u64::MAX,
            begin: u64::MAX,
            page: u64::MAX,
        };
        let page = Page {
            cursor,
            sequence: u64::MAX,
            scanned: u64::MAX,
            total: u64::MAX,
            partial: true,
            changed: true,
            retry_advance: true,
            progress: Progress::Continue,
            rows: (0..PER_PAGE)
                .map(|event| Original {
                    event: hex(&[event as u8; 32]),
                    attachment: hex(&[255; 32]),
                    name: name.clone(),
                    size: 128 * 1024 * 1024,
                    direction: Direction::Unknown,
                })
                .collect(),
        };
        let encoded = serde_json::to_vec(&encode_page(&page)?)?.len();
        let positions = vec![
            Position {
                epoch: u64::MAX,
                height: u32::MAX,
                event: [255; 32]
            };
            db::groups::HISTORY_LIMIT
        ];
        let slice_bytes = positions.capacity() * std::mem::size_of::<Position>();
        assert!(encoded > 4096 && encoded <= MAX_REPLY);
        assert!(slice_bytes + 3 * encoded < 512 * 1024);
        assert!(matches_name(&page.rows[0], &filename_filter(" яЯ ")?));
        Ok(())
    }
}
