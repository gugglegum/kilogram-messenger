//! Read-only pages from a sealed generation of the selected Direct card.
use super::*;

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchivedOriginal {
    pub id: [u8; 32],
    pub incoming: bool,
    pub text: String,
    pub file: Option<ArchivedFile>,
    pub local_copy: Option<ArchivedLocalCopy>,
    pub version: Option<[u8; 32]>,
    pub retracted: bool,
    pub conflict: bool,
}

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchivedLocalCopy {
    pub object: [u8; 32],
    pub revision: u64,
    pub review: Option<([u8; 32], String)>,
}

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchivedFile {
    pub attachment: [u8; 32],
    pub name: String,
    pub size: u64,
}

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchivedPage {
    continuation: Option<String>,
    saved_position: Option<String>,
    pub originals: Vec<ArchivedOriginal>,
    legacy_draft: Option<ArchivedLegacyDraft>,
}

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchivedLegacyDraft {
    account: [u8; 32],
    incarnation: [u8; 32],
    relationship: [u8; 32],
    context: [u8; 32],
    peer_account: [u8; 32],
    peer_device: [u8; 32],
    peer_certificate: [u8; 32],
}

impl ArchivedLegacyDraft {
    fn binding(&self) -> kilogram_first_dialog::composer::ContextBinding {
        decision::selection::Binding {
            account: self.account,
            incarnation: self.incarnation,
            context: kilogram_state::indexed_dialog::contacts::ContextRef {
                relationship: self.relationship,
                context: self.context,
            },
            peer_account: self.peer_account,
            peer_device: self.peer_device,
            peer_certificate: self.peer_certificate,
        }.draft_binding()
    }
}

impl ArchivedPage {
    pub fn has_saved_position(&self) -> bool {
        self.saved_position.is_some()
    }

    pub fn has_more(&self) -> bool {
        self.continuation.is_some()
    }
}

#[derive(Clone)]
pub enum ArchiveContent {
    Generations(Vec<u64>),
    Page { generation: u64, page: ArchivedPage },
}

#[derive(Clone)]
pub struct ArchiveResult {
    pub id: u64,
    query: ArchiveRead,
    pub content: std::result::Result<ArchiveContent, String>,
}

#[derive(Clone)]
pub(in crate::peer_chat) enum ArchiveRead {
    Generations,
    Page { generation: u64, cursor: Option<String> },
}

#[derive(Default)]
pub(super) struct ArchivePort {
    pending: Option<(u64, decision::selection::Binding)>,
    read: Option<(decision::selection::Binding, Arc<ArchiveResult>)>,
    file: ArchiveFileSlot,
}

impl AppHandle {
    fn archive_read(&self, choice: &ChoiceRef, work: ArchiveRead) -> Result<u64> {
        self.ui.check_open()?;
        self.scope(&choice.scope)?;
        let target = choice.choice.binding.clone();
        let reader = self.port.reads.try_lock().map_err(|_| anyhow::anyhow!("История ещё загружается"))?
            .as_ref().context("История ещё открывается")?.clone();
        let id = {
            let mut state = self.port.state.try_lock().map_err(|_| anyhow::anyhow!("История ещё загружается"))?;
            Port::allocate(&mut state)?
        };
        let mut archive = self.port.archive.try_lock().map_err(|_| anyhow::anyhow!("История ещё загружается"))?;
        ensure!(archive.pending.is_none(), "Предыдущий запрос истории ещё выполняется");
        reader.try_send(Read { id, target: target.clone(), task: ReadTask::Archive(work) })
            .map_err(|_| anyhow::anyhow!("История ещё загружается"))?;
        archive.pending = Some((id, target));
        archive.read = None;
        Ok(id)
    }

    pub fn archive_generations(&self, choice: &ChoiceRef) -> Result<u64> {
        self.archive_read(choice, ArchiveRead::Generations)
    }

    pub fn archive_first(&self, choice: &ChoiceRef, result: u64, generation: u64) -> Result<u64> {
        self.scope(&choice.scope)?;
        let archive = self.port.archive.try_lock().map_err(|_| anyhow::anyhow!("История ещё загружается"))?;
        ensure!(archive.read.as_ref().is_some_and(|(target, got)| *target == choice.choice.binding && got.id == result
            && matches!(&got.content, Ok(ArchiveContent::Generations(list)) if list.contains(&generation))),
            "Список прежних периодов изменился");
        drop(archive);
        self.archive_read(choice, ArchiveRead::Page { generation, cursor: None })
    }

    pub fn archive_next(&self, choice: &ChoiceRef, result: u64) -> Result<u64> {
        self.scope(&choice.scope)?;
        let archive = self.port.archive.try_lock().map_err(|_| anyhow::anyhow!("История ещё загружается"))?;
        let (_, found) = archive.read.as_ref().filter(|(target, got)| *target == choice.choice.binding && got.id == result)
            .context("Страница изменилась")?;
        let Ok(ArchiveContent::Page { generation, page }) = &found.content else { anyhow::bail!("Страница изменилась"); };
        let cursor = Some(page.continuation.clone().context("Продолжения нет")?);
        let generation = *generation;
        drop(archive);
        self.archive_read(choice, ArchiveRead::Page { generation, cursor })
    }

    pub fn archive_saved_position(&self, choice: &ChoiceRef, result: u64) -> Result<u64> {
        self.scope(&choice.scope)?;
        let archive = self.port.archive.try_lock().map_err(|_| anyhow::anyhow!("История ещё загружается"))?;
        let (_, found) = archive.read.as_ref().filter(|(target, got)| *target == choice.choice.binding && got.id == result)
            .context("Страница изменилась")?;
        let Ok(ArchiveContent::Page { generation, page }) = &found.content else { anyhow::bail!("Страница изменилась"); };
        let cursor = Some(page.saved_position.clone().context("Сохранённая позиция недоступна")?);
        let generation = *generation;
        drop(archive);
        self.archive_read(choice, ArchiveRead::Page { generation, cursor })
    }

    pub fn archive_status(&self, choice: &ChoiceRef, id: u64) -> Option<Arc<ArchiveResult>> {
        self.scope(&choice.scope).ok()?;
        self.port.archive.try_lock().ok()?.read.as_ref()
            .filter(|(target, row)| *target == choice.choice.binding && row.id == id)
            .map(|(_, row)| row.clone())
    }

    pub fn archived_legacy_draft(&self, choice: &ChoiceRef, page_id: u64)
        -> Option<zeroize::Zeroizing<String>>
    {
        let held = self.archive_status(choice, page_id)?;
        let Ok(ArchiveContent::Page { page, .. }) = &held.content else { return None; };
        let address = page.legacy_draft.as_ref()?;
        let current = &choice.choice.binding.context;
        if address.relationship != current.relationship || address.context == current.context {
            return None;
        }
        let expected = address.binding();
        let state = self.port.state.try_lock().ok()?;
        let snapshot = state.view.composers.as_ref().filter(|value| value.available)?;
        let slot = snapshot.slot(&expected.context)?;
        if slot.binding.as_ref() != Some(&expected) || slot.text.is_empty() {
            return None;
        }
        let archive = self.port.archive.try_lock().ok()?;
        let (_, active) = archive.read.as_ref()?;
        // A replaced page can't adopt the previous draft observation.
        if !Arc::ptr_eq(&held, active) {
            return None;
        }
        Some(zeroize::Zeroizing::new(slot.text.clone()))
    }

    pub fn archive_refresh(&self, choice: &ChoiceRef, page_id: u64) -> Result<u64> {
        let current = self.archive_status(choice, page_id).context("Страница истории изменилась")?;
        ensure!(matches!(&current.query, ArchiveRead::Page { .. }), "Страница истории изменилась");
        self.archive_read(choice, current.query.clone())
    }

    pub fn archive_cancel(&self, id: u64) {
        let Ok(mut archive) = self.port.archive.lock() else { return; };
        if archive.pending.as_ref().is_some_and(|(active, _)| *active == id) { archive.pending = None; }
        if archive.read.as_ref().is_some_and(|(_, row)| row.id == id) { archive.read = None; }
    }
}

impl Port {
    pub(in crate::peer_chat) fn archive_is_current(&self, id: u64, target: &decision::selection::Binding) -> bool {
        self.archive.lock().is_ok_and(|archive| archive.pending.as_ref()
            .is_some_and(|(active, binding)| *active == id && binding == target))
    }

    pub(in crate::peer_chat) fn archive_result(&self, id: u64, target: decision::selection::Binding,
        task: ArchiveRead, result: Result<serde_json::Value>) {
        let parsed = result.and_then(|payload| match task.clone() {
            ArchiveRead::Generations => {
                let values: Vec<u64> = serde_json::from_value(payload["generations"].clone())?;
                ensure!(values.len() <= 3 && values.windows(2).all(|pair| pair[0] > pair[1]), "Список прежних периодов недоступен");
                Ok(ArchiveContent::Generations(values))
            }
            ArchiveRead::Page { generation, .. } => {
                ensure!(payload["generation"].as_u64() == Some(generation), "Получен другой период истории");
                let page: ArchivedPage = serde_json::from_value(payload["page"].clone())?;
                ensure!(page.originals.len() <= 4, "Размер страницы прежней истории");
                for cursor in [page.continuation.as_ref(), page.saved_position.as_ref()].into_iter().flatten() {
                    kilogram_runtime_ipc::ordered2::HistoryCursor2::from_checkpoint(cursor)?;
                }
                Ok(ArchiveContent::Page { generation, page })
            }
        });
        let Ok(mut archive) = self.archive.lock() else { return; };
        if !archive.pending.as_ref().is_some_and(|(active, binding)| *active == id && *binding == target) { return; }
        archive.pending = None;
        archive.read = Some((target, Arc::new(ArchiveResult { id, query: task, content: parsed.map_err(|_| "Не удалось проверить сохранённую страницу".into()) })));
        drop(archive);
        (self.repaint)();
    }
}

#[derive(Clone, Copy, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(in crate::peer_chat) struct SealedFile {
    pub generation: u64,
    pub event: [u8; 32],
    pub attachment: [u8; 32],
    pub object: [u8; 32],
    pub revision: u64,
}

#[derive(Clone)]
pub struct SavedFileRef {
    source: SealedFile,
    page_id: u64,
    target: Arc<decision::selection::Target>,
}

impl AppHandle {
    pub fn archived_file_ref(
        &self,
        choice: &ChoiceRef,
        page_id: u64,
        event: [u8; 32],
    ) -> Result<SavedFileRef> {
        self.ui.check_open()?;
        self.scope(&choice.scope)?;
        let target = self.ui.prompts.selection.try_offered()?
            .filter(|target| target.binding == choice.choice.binding)
            .context("Переписка изменилась")?;
        let result = self.archive_status(choice, page_id).context("Страница истории изменилась")?;
        let Ok(ArchiveContent::Page { generation, page }) = &result.content else {
            anyhow::bail!("Страница истории изменилась");
        };
        let row = page.originals.iter().find(|row| row.id == event && !row.retracted && !row.conflict)
            .context("Прежнее вложение изменилось")?;
        let file = row.file.as_ref().context("Прежнее вложение изменилось")?;
        let local = row.local_copy.as_ref().context("Проверенная местная копия недоступна")?;
        Ok(SavedFileRef {
            source: SealedFile { generation: *generation, event, attachment: file.attachment,
                object: local.object, revision: local.revision },
            page_id,
            target,
        })
    }
}

impl Port {
    pub(in crate::peer_chat) fn archived_file_is_current(
        &self,
        selected: &SavedFileRef,
    ) -> Result<()> {
        let archive = self.archive.try_lock().map_err(|_| anyhow::anyhow!("Страница ещё загружается"))?;
        let (_, found) = archive.read.as_ref()
            .filter(|(binding, page)| *binding == selected.target.binding && page.id == selected.page_id)
            .context("Страница истории изменилась")?;
        let Ok(ArchiveContent::Page { generation, page }) = &found.content else {
            anyhow::bail!("Страница истории изменилась");
        };
        let source = selected.source;
        ensure!(
            *generation == source.generation && page.originals.iter().any(|row| {
                row.id == source.event && !row.retracted && !row.conflict
                    && row.file.as_ref().is_some_and(|file| file.attachment == source.attachment)
                    && row.local_copy.as_ref().is_some_and(|copy|
                        copy.object == source.object && copy.revision == source.revision)
            }),
            "Копия прежнего файла изменилась"
        );
        Ok(())
    }
}

#[derive(Clone, serde::Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum ArchiveFileAction {
    Export { request: [u8; 32], destination: String, conflict: Option<[u8; 32]> },
    Status { request: [u8; 32] },
    Cancel { request: [u8; 32] },
    Check { request: [u8; 32], discard: bool },
    Close { request: [u8; 32], manual: bool },
}

pub(in crate::peer_chat) struct ArchiveFileInput {
    pub id: u64,
    pub file: SavedFileRef,
    pub action: ArchiveFileAction,
}

impl ArchiveFileInput {
    pub fn check(&self, port: &Port, selection: &decision::selection::Selection) -> Result<()> {
        ensure!(selection.is_current(&self.file.target), "Переписка изменилась");
        port.archived_file_is_current(&self.file)
    }

    pub fn request(&self) -> serde_json::Value {
        let context = self.file.target.binding.context;
        serde_json::json!({
            "op": "archived-direct-file",
            "target": {
                "relationship": artifact::hex(&context.relationship),
                "context": artifact::hex(&context.context),
            },
            "source": self.file.source,
            "work": self.action,
        })
    }
}

#[derive(Clone)]
pub struct ArchiveFileReply {
    pub state: String,
    pub acknowledge: bool,
}

#[derive(Default)]
struct ArchiveFileSlot {
    input: Option<ArchiveFileInput>,
    running: Option<(u64, SavedFileRef)>,
    reply: Option<(u64, SavedFileRef, ArchiveFileReply)>,
}

impl SavedFileRef {
    fn same(&self, other: &Self) -> bool {
        self.page_id == other.page_id && self.source == other.source
            && Arc::ptr_eq(&self.target, &other.target)
    }
}

impl AppHandle {
    pub fn archive_file_action(&self, file: &SavedFileRef, action: ArchiveFileAction) -> Result<u64> {
        self.ui.check_open()?;
        ensure!(self.ui.prompts.selection.is_current(&file.target), "Переписка изменилась");
        self.port.archived_file_is_current(file)?;
        let id = {
            let mut state = self.port.state.try_lock().map_err(|_| anyhow::anyhow!("Представление занято"))?;
            Port::allocate(&mut state)?
        };
        let mut archive = self.port.archive.try_lock().map_err(|_| anyhow::anyhow!("История ещё загружается"))?;
        let slot = &mut archive.file;
        ensure!(slot.input.is_none() && slot.running.is_none(), "Предыдущее действие с файлом выполняется");
        slot.input = Some(ArchiveFileInput { id, file: file.clone(), action });
        slot.reply = None;
        Ok(id)
    }

    pub fn archive_file_reply(&self, file: &SavedFileRef, id: u64) -> Option<ArchiveFileReply> {
        if !self.ui.prompts.selection.is_current(&file.target) { return None; }
        let archive = self.port.archive.try_lock().ok()?;
        let (_, _, outcome) = archive.file.reply.as_ref()
            .filter(|(request, source, _)| *request == id && source.same(file))?;
        Some(outcome.clone())
    }
}

impl Port {
    pub(in crate::peer_chat) fn next_archive_file(&self) -> Option<ArchiveFileInput> {
        let mut archive = self.archive.try_lock().ok()?;
        let input = archive.file.input.take()?;
        archive.file.running = Some((input.id, input.file.clone()));
        Some(input)
    }

    pub(in crate::peer_chat) fn finish_archive_file(
        &self, input: ArchiveFileInput, outcome: Result<serde_json::Value>,
    ) {
        let response = match outcome {
            Ok(raw) => {
                let state = match raw["state"].as_str() {
                    Some(state @ ("absent" | "writing" | "saved" | "conflict" | "cancelled" |
                          "unknown" | "failed" | "cancelling" | "checking-export" | "changed" |
                          "cleanup" | "content-present" | "destination-missing" | "content-different" |
                          "temporary-only" | "both-paths" | "check-unavailable")) => state,
                    _ if raw["accepted"] == true => "closed",
                    _ => "unknown",
                };
                ArchiveFileReply { state: state.into(), acknowledge: raw["acknowledge"] == true }
            }
            // A lost answer to a user action never invites another write.
            Err(_) => ArchiveFileReply { state: "unknown".into(), acknowledge: false },
        };
        let Ok(mut archive) = self.archive.lock() else { return; };
        let slot = &mut archive.file;
        if slot.running.as_ref().is_some_and(|(id, source)| *id == input.id && source.same(&input.file)) {
            slot.running = None;
            slot.reply = Some((input.id, input.file, response));
        }
        drop(archive);
        (self.repaint)();
    }
}
