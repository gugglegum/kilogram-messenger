//! Ephemeral search of authenticated local originals on the existing Owner.
use super::{db, owner::Owner2};
use anyhow::{Context, Result, ensure};
use db::groups::{Application, Phase, Position, Record};
use db::reading::{Point, Target};
use kilogram_first_dialog::artifact::{hex, id};
use kilogram_protocol::{channels_v1::Kind, groups_v1::Head, ordered_dialog_v2::Id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const PER_STEP: usize = 4;
const PER_PORTION: u64 = 256;
const PER_PAGE: usize = 16;
const MAX_REPLY: usize = 16 * 1024;
const MAX_FRAGMENT: usize = 128;
const MAX_FOLDED_BODY: usize = 64 * 1024;
pub(crate) const IDLE: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchProgress {
    Scanning,
    Continue,
    Complete,
    Unavailable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchHit {
    pub event: String,
    pub file: bool,
    pub excerpt: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchPage {
    pub token: String,
    pub step: u64,
    pub page: u64,
    pub scanned: u64,
    pub total: u64,
    pub matches: u64,
    pub coverage_limited: bool,
    pub progress: SearchProgress,
    pub hits: Vec<SearchHit>,
    #[cfg(debug_assertions)]
    #[serde(default, skip_serializing)]
    pub timing: Option<SearchTiming>,
}

#[cfg(debug_assertions)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchTiming {
    pub token: String,
    pub step: u64,
    pub wall_us: u64,
    pub elapsed_us: u64,
}

#[derive(Default)]
pub(super) struct SearchState {
    nonce: Option<String>,
    sequence: u64,
    active: Option<Session>,
}

impl SearchState {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.active.as_ref().map(|session| session.deadline)
    }

    pub(super) fn invalidate(&mut self) {
        self.active = None;
    }

    pub(super) fn expire(&mut self, now: Instant) {
        if self
            .active
            .as_ref()
            .is_some_and(|session| now >= session.deadline)
        {
            self.invalidate();
        }
    }

    pub(super) fn cancel(&mut self, token: &str) {
        if self
            .active
            .as_ref()
            .is_some_and(|session| session.page.token == token)
        {
            self.invalidate();
        }
    }
}

enum Slice {
    Direct {
        ordinal: u8,
        view: Id,
        cursor: db::HistoryCursor,
    },
    Room {
        head: Head,
        phase: Phase,
        kind: Kind,
        positions: Vec<Position>,
    },
}

struct Session {
    target: Target,
    slice: Slice,
    projection: u64,
    deadline: Instant,
    needle: String,
    page: SearchPage,
    points: Vec<(Point, VersionStamp)>,
    portion_start: u64,
    last_step_started_page: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub(super) struct VersionStamp {
    event: Option<String>,
    version: u8,
    retracted: bool,
    conflict: bool,
}

impl VersionStamp {
    fn read(value: &Value) -> Result<Self> {
        if value.is_null() {
            return Ok(Self::default());
        }
        let stamp: Self = serde_json::from_value(value.clone()).context("Версия недоступна")?;
        ensure!(stamp.event.is_some(), "Версия недоступна");
        Ok(stamp)
    }

    pub(super) fn agrees_with(&self, value: &Value) -> bool {
        Self::read(value).is_ok_and(|stamp| stamp == *self)
    }

    fn current_text<'a>(&self, version: &'a Value, original: &'a str) -> Result<Option<&'a str>> {
        if self.retracted {
            return Ok(None);
        }
        if self.version == 0 {
            return Ok(Some(original));
        }
        Ok(Some(
            version["text"]
                .as_str()
                .context("Текущая версия недоступна")?,
        ))
    }
}

impl Owner2 {
    pub(super) fn search_begin(&mut self, target: Target, query: &str) -> Result<Value> {
        self.search.invalidate();
        let needle = needle(query)?;
        let (slice, total, coverage_limited) = match target {
            Target::Direct(reference) => {
                let ordinal = self.repository.resolve_context(reference)?.ordinal();
                let start = self.repository.history_start(ordinal)?;
                let total = start
                    .frontiers
                    .into_iter()
                    .try_fold(0u64, |total, frontier| {
                        total.checked_add(frontier.checked_sub(1)?)
                    })
                    .context("Граница истории")?;
                (
                    Slice::Direct {
                        ordinal,
                        view: start.view,
                        cursor: start.cursor,
                    },
                    total,
                    false,
                )
            }
            Target::Room(room) => {
                let record = self.search_room(room)?;
                let positions: Vec<_> = record.events.iter().copied().collect();
                ensure!(positions.len() <= 4096, "Граница истории");
                let kind = record.kind()?;
                let skipped = kind == Kind::Channel
                    && self
                        .repository
                        .channel_state(room)?
                        .context("История канала недоступна")?
                        .skipped
                        != 0;
                let total = positions.len() as u64;
                let gaps = !record.gaps.is_empty() || skipped;
                (
                    Slice::Room {
                        head: record.head,
                        phase: record.phase,
                        kind,
                        positions,
                    },
                    total,
                    gaps,
                )
            }
        };
        let sequence = self
            .search
            .sequence
            .checked_add(1)
            .context("Граница сеанса поиска")?;
        if self.search.nonce.is_none() {
            self.search.nonce = Some(id()?);
        }
        let nonce = self
            .search
            .nonce
            .as_deref()
            .context("Сеанс поиска недоступен")?;
        let page = SearchPage {
            token: format!("{nonce}.{sequence}"),
            step: 0,
            page: 1,
            scanned: 0,
            total,
            matches: 0,
            coverage_limited,
            progress: if total == 0 {
                SearchProgress::Complete
            } else {
                SearchProgress::Scanning
            },
            hits: Vec::new(),
            #[cfg(debug_assertions)]
            timing: None,
        };
        let reply = encode_page(&page)?;
        self.search.sequence = sequence;
        self.search.active = Some(Session {
            target,
            slice,
            projection: self.repository.projection_generation(),
            deadline: Instant::now() + IDLE,
            needle,
            page,
            points: Vec::new(),
            portion_start: 0,
            last_step_started_page: false,
        });
        Ok(reply)
    }

    fn search_room(&self, room: Id) -> Result<Record> {
        let record = self
            .repository
            .group_record(room)?
            .context("История недоступна")?;
        ensure!(record.phase != Phase::Retiring, "Идёт удаление архива");
        Ok(record)
    }

    fn search_session(&mut self, token: &str) -> Result<(Session, Option<Record>)> {
        self.search.expire(Instant::now());
        ensure!(
            self.search
                .active
                .as_ref()
                .is_some_and(|session| session.page.token == token),
            "Поиск завершён. Начните новый поиск"
        );
        let session = self.search.active.take().context("Сеанс поиска завершён")?;
        ensure!(
            !self.repository.requires_reopen()
                && session.projection == self.repository.projection_generation(),
            "История изменилась. Повторите поиск"
        );
        let record = match (session.target, &session.slice) {
            (Target::Direct(reference), Slice::Direct { ordinal, view, .. }) => {
                ensure!(
                    self.repository.resolve_context(reference)?.ordinal() == *ordinal
                        && self.repository.history_position(*ordinal, None)?.view == *view,
                    "Переписка изменилась. Повторите поиск"
                );
                None
            }
            (
                Target::Room(room),
                Slice::Room {
                    head, phase, kind, ..
                },
            ) => {
                let record = self.search_room(room)?;
                ensure!(
                    record.head == *head && record.phase == *phase && record.kind()? == *kind,
                    "Переписка изменилась. Повторите поиск"
                );
                Some(record)
            }
            _ => anyhow::bail!("Переписка изменилась. Повторите поиск"),
        };
        Ok((session, record))
    }

    pub(super) fn search_status(&mut self, token: &str) -> Result<Value> {
        let (session, _) = self.search_session(token)?;
        self.search.active = Some(session);
        Ok(Value::Null)
    }

    pub(super) fn search_step(&mut self, token: &str, step: u64, next_page: bool) -> Result<Value> {
        let (mut session, record) = self.search_session(token)?;
        let reply = session.step(self, record.as_ref(), step, next_page);
        self.search.active = Some(session);
        reply
    }

    pub(super) fn search_point(
        &mut self,
        token: &str,
        page: u64,
        event: Id,
    ) -> Result<(Target, Point, VersionStamp)> {
        let (mut session, record) = self.search_session(token)?;
        let result = session.point(self, record.as_ref(), page, event);
        if result.is_ok() {
            session.deadline = Instant::now() + IDLE;
        }
        self.search.active = Some(session);
        result
    }

    fn search_direct_hit(
        &self,
        ordinal: u8,
        row: &db::HistoryRow,
        needle: &str,
    ) -> Result<Option<(SearchHit, VersionStamp)>> {
        if let Some(file) = &row.attachment {
            return matched(row.id, true, &file.name, needle, VersionStamp::default());
        }
        let active = self
            .repository
            .revisions_required(db::revisions::Location::Contact(ordinal), [0; 32])?;
        let version = if active {
            self.direct_version_projection(ordinal, row.id)?
        } else {
            Value::Null
        };
        projected_hit(row.id, &row.text, needle, &version)
    }

    fn search_room_hit(
        &self,
        record: &Record,
        position: Position,
        row: db::groups::History,
        needle: &str,
    ) -> Result<Option<(SearchHit, VersionStamp)>> {
        ensure!(
            !row.waiting
                && row.height == position.height
                && row.event.header().head.epoch == position.epoch,
            "Строка истории недоступна"
        );
        let event = position.event;
        match row.event {
            Application::Revision(_) | Application::ReplyRevision(_) | Application::Reaction(_) => Ok(None),
            Application::Text(text) => {
                let version = self.group_version_projection(record, event, false)?;
                projected_hit(event, &text.data.text, needle, &version)
            }
            Application::Reply(reply) => {
                let version = self.group_version_projection(record, event, true)?;
                projected_hit(event, &reply.data.text.body, needle, &version)
            }
            Application::File(_) => {
                let (_, descriptor) = self.group_file_descriptor(record.id(), event)?;
                matched(
                    event,
                    true,
                    descriptor.metadata.name(),
                    needle,
                    VersionStamp::default(),
                )
            }
        }
    }
}

impl Session {
    fn step(
        &mut self,
        owner: &mut Owner2,
        record: Option<&Record>,
        step: u64,
        next_page: bool,
    ) -> Result<Value> {
        if step != 0 && step == self.page.step && next_page == self.last_step_started_page {
            return encode_page(&self.page);
        }
        ensure!(
            Some(step) == self.page.step.checked_add(1),
            "Шаг поиска изменился"
        );
        let mut page = self.page.clone();
        let mut points = self.points.clone();
        let mut portion_start = self.portion_start;
        if next_page {
            ensure!(
                page.progress == SearchProgress::Continue,
                "Продолжение недоступно"
            );
            page.page = page.page.checked_add(1).context("Граница страниц поиска")?;
            page.hits.clear();
            points.clear();
            portion_start = page.scanned;
        } else {
            ensure!(
                page.progress == SearchProgress::Scanning,
                "Продолжение недоступно"
            );
        }
        let limit = PER_STEP
            .min(PER_PAGE - page.hits.len())
            .min((PER_PORTION - (page.scanned - portion_start)) as usize);
        ensure!(limit > 0, "Граница порции поиска");
        let first = page.scanned;
        let batch = self.scan(owner, record, first, limit);
        let (count, hits, next_cursor) = match batch {
            Ok((count, hits, cursor)) if count > 0 => (count as u64, hits, cursor),
            _ => {
                // Keep the earlier confirmed page and checkpoint. Never count an
                // unreadable row or report completion of the unvisited suffix.
                let mut stopped = self.page.clone();
                stopped.step = step;
                stopped.progress = SearchProgress::Unavailable;
                let reply = encode_page(&stopped)?;
                self.page = stopped;
                self.last_step_started_page = next_page;
                return Ok(reply);
            }
        };
        for (point, hit, stamp) in hits {
            page.hits.push(hit);
            points.push((point, stamp));
            page.matches = page.matches.checked_add(1).context("Граница совпадений")?;
        }
        page.scanned = first.checked_add(count).context("Граница истории")?;
        ensure!(page.scanned <= page.total, "Срез истории изменился");
        page.step = step;
        page.progress = if page.scanned == page.total {
            SearchProgress::Complete
        } else if page.hits.len() == PER_PAGE || page.scanned - portion_start == PER_PORTION {
            SearchProgress::Continue
        } else {
            SearchProgress::Scanning
        };
        let reply = encode_page(&page)?;
        if let (Slice::Direct { cursor, .. }, Some(next)) = (&mut self.slice, next_cursor) {
            *cursor = next;
        }
        self.points = points;
        self.page = page;
        self.portion_start = portion_start;
        self.last_step_started_page = next_page;
        if next_page {
            self.deadline = Instant::now() + IDLE;
        }
        Ok(reply)
    }

    fn scan(
        &self,
        owner: &mut Owner2,
        record: Option<&Record>,
        first: u64,
        limit: usize,
    ) -> Result<ScanBatch> {
        let mut hits = Vec::new();
        match &self.slice {
            Slice::Direct {
                ordinal,
                view,
                cursor,
            } => {
                let page = owner.repository.history(*ordinal, Some(cursor), limit)?;
                ensure!(
                    page.view == *view && page.cursor != *cursor,
                    "Локальный срез недоступен"
                );
                let count = page.items.len();
                let end = first.checked_add(count as u64).context("Граница истории")?;
                ensure!(
                    page.finished == (end == self.page.total),
                    "Локальный срез недоступен"
                );
                for row in page.items.iter().filter(|row| !row.revision) {
                    if let Some((hit, stamp)) =
                        owner.search_direct_hit(*ordinal, row, &self.needle)?
                    {
                        let point = page
                            .reading_points
                            .iter()
                            .find(|point| point.event == row.id)
                            .context("Позиция результата недоступна")?;
                        hits.push((Point::Direct(*point), hit, stamp));
                    }
                }
                Ok((count, hits, Some(page.cursor)))
            }
            Slice::Room { positions, .. } => {
                let record = record.context("История недоступна")?;
                let start = usize::try_from(first)?;
                let positions = &positions[start..positions.len().min(start + limit)];
                let ids = positions
                    .iter()
                    .map(|position| position.event)
                    .collect::<Vec<_>>();
                ensure!(
                    positions
                        .iter()
                        .all(|position| record.events.binary_search(position).is_ok()),
                    "Локальный срез недоступен"
                );
                let rows = owner.repository.group_history(record.id(), &ids)?;
                ensure!(rows.len() == positions.len(), "Локальный срез недоступен");
                for (position, (row, _)) in positions.iter().zip(rows) {
                    if let Some((hit, stamp)) =
                        owner.search_room_hit(record, *position, row, &self.needle)?
                    {
                        hits.push((Point::Room(*position), hit, stamp));
                    }
                }
                Ok((positions.len(), hits, None))
            }
        }
    }

    fn point(
        &self,
        owner: &mut Owner2,
        record: Option<&Record>,
        page: u64,
        event: Id,
    ) -> Result<(Target, Point, VersionStamp)> {
        ensure!(page == self.page.page, "Страница поиска изменилась");
        let selected = hex(&event);
        let index = self
            .page
            .hits
            .iter()
            .position(|hit| hit.event == selected)
            .context("Результат устарел")?;
        let (point, stamp) = &self.points[index];
        let current = match (&self.slice, *point) {
            (Slice::Direct { ordinal, .. }, Point::Direct(point)) => {
                let row = owner
                    .repository
                    .history_point(*ordinal, event)?
                    .context("Оригинал недоступен")?;
                ensure!(
                    !row.revision && row.id == point.event && row.role == point.role,
                    "Оригинал недоступен"
                );
                owner.search_direct_hit(*ordinal, &row, &self.needle)?
            }
            (Slice::Room { .. }, Point::Room(position)) => {
                let record = record.context("История недоступна")?;
                ensure!(
                    record.events.binary_search(&position).is_ok(),
                    "Оригинал недоступен"
                );
                let row = owner
                    .repository
                    .group_event(record.id(), event)?
                    .context("Оригинал недоступен")?;
                owner.search_room_hit(record, position, row, &self.needle)?
            }
            _ => anyhow::bail!("Оригинал недоступен"),
        };
        ensure!(
            current
                .as_ref()
                .is_some_and(|(hit, current)| current == stamp
                    && hit.file == self.page.hits[index].file
                    && hit.event == selected),
            "Версия результата изменилась"
        );
        Ok((self.target, *point, stamp.clone()))
    }
}

type ScanBatch = (
    usize,
    Vec<(Point, SearchHit, VersionStamp)>,
    Option<db::HistoryCursor>,
);

fn encode_page(page: &SearchPage) -> Result<Value> {
    let response = json!(page);
    ensure!(
        serde_json::to_vec(&response)?.len() <= MAX_REPLY,
        "Граница ответа поиска"
    );
    Ok(response)
}

fn needle(raw: &str) -> Result<String> {
    ensure!(
        raw.len() <= 256 && raw.chars().count() <= 96,
        "Слишком длинный запрос"
    );
    let raw = raw.trim();
    ensure!(!raw.is_empty(), "Введите текст для поиска");
    ensure!(
        !raw.chars().any(char::is_control),
        "Введите запрос в одну строку"
    );
    Ok(raw.chars().flat_map(char::to_lowercase).collect())
}

fn projected_hit(
    event: Id,
    original: &str,
    needle: &str,
    version: &Value,
) -> Result<Option<(SearchHit, VersionStamp)>> {
    let stamp = VersionStamp::read(version)?;
    match stamp.current_text(version, original)? {
        Some(body) => matched(event, false, body, needle, stamp),
        None => Ok(None),
    }
}

fn matched(
    event: Id,
    file: bool,
    body: &str,
    needle: &str,
    stamp: VersionStamp,
) -> Result<Option<(SearchHit, VersionStamp)>> {
    let mut folded = String::new();
    for lower in body.chars().flat_map(char::to_lowercase) {
        ensure!(
            folded.len() + lower.len_utf8() <= MAX_FOLDED_BODY,
            "Граница строки поиска"
        );
        folded.push(lower);
    }
    let Some(offset) = folded.find(needle) else {
        return Ok(None);
    };
    let mut folded_end = 0;
    let start = body
        .char_indices()
        .find_map(|(index, ch)| {
            folded_end += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
            (folded_end > offset).then_some(index)
        })
        .context("Позиция совпадения недоступна")?;
    let left = body.ceil_char_boundary(start.saturating_sub(32));
    let prefix = if left > 0 { "…" } else { "" };
    let allowed = MAX_FRAGMENT - prefix.len();
    let (end, suffix) = if body.len() - left > allowed {
        (body.floor_char_boundary(left + allowed - "…".len()), "…")
    } else {
        (body.len(), "")
    };
    let hit = SearchHit {
        event: hex(&event),
        file,
        excerpt: format!("{prefix}{}{suffix}", &body[left..end]),
    };
    Ok(Some((hit, stamp)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_search_literal_and_response_limits_preserve_scalar_boundaries() -> Result<()> {
        let query = needle("   ФАЙЛ İ ЯПОНИЯ   ")?;
        let text = format!("{}Файл İ Япония{}", "あ".repeat(90), "😊".repeat(90));
        let (hit, _) = matched([1; 32], false, &text, &query, VersionStamp::default())?
            .context("Literal hit")?;
        assert!(hit.excerpt.starts_with('…') && hit.excerpt.ends_with('…'));
        assert!(hit.excerpt.len() <= 128 && hit.excerpt.contains("Файл İ Япония"));
        for (different, term) in [
            ("ёлка", "ЕЛКА"),
            ("résumé", "re\u{301}sume\u{301}"),
            ("a  b", "a b"),
            ("Straße", "strasse"),
        ] {
            assert!(
                matched(
                    [2; 32],
                    true,
                    different,
                    &needle(term)?,
                    VersionStamp::default()
                )?
                .is_none()
            );
        }
        for invalid in ["  ".into(), "x\ny".into(), "ю".repeat(97), "界".repeat(86)] {
            assert!(needle(&invalid).is_err());
        }
        let page = SearchPage {
            token: "1".repeat(85),
            step: 4,
            page: 1,
            scanned: 16,
            total: 16,
            matches: 16,
            coverage_limited: false,
            progress: SearchProgress::Complete,
            hits: (0..16)
                .map(|id| SearchHit {
                    event: hex(&[id; 32]),
                    file: false,
                    excerpt: "\0".repeat(128),
                })
                .collect(),
            #[cfg(debug_assertions)]
            timing: None,
        };
        assert!(serde_json::to_vec(&encode_page(&page)?)?.len() <= MAX_REPLY);
        assert!(
            matched(
                [0; 32],
                false,
                &"a".repeat(MAX_FOLDED_BODY + 1),
                "a",
                VersionStamp::default()
            )
            .is_err()
        );
        Ok(())
    }
}
