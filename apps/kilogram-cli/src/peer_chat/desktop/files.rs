use super::*;
use serde::Deserialize;

#[derive(Clone, Deserialize)]
pub struct FileCard {
    pub object: String,
    pub attachment: String,
    pub revision: u64,
    pub size: u64,
    pub state: String,
    pub name: Option<String>,
    pub event: Option<String>,
    pub chunks: Option<u32>,
    #[serde(default)]
    pub verification_reported: bool,
}

#[derive(Clone, Deserialize)]
pub struct ExportReview {
    pub id: String,
    pub destination: String,
    pub state: String,
    pub cleanup: bool,
    pub temporary_name: Option<String>,
    pub os_error: Option<i32>,
    pub orphaned: bool,
    #[serde(default)]
    pub can_check: bool,
    #[serde(default)]
    pub can_discard: bool,
}

#[derive(Clone, Default, Deserialize)]
pub struct FileStatus {
    pub supported: bool,
    pub records: Vec<FileCard>,
    #[serde(default)]
    pub exports: Vec<ExportReview>,
    #[serde(skip)]
    pub action: Option<String>,
    #[serde(skip)]
    pub action_id: Option<String>,
}

#[derive(Default)]
pub(super) struct FilePort {
    context: String,
    view: FileStatus,
    input: Option<FileCommand>,
    unresolved: BTreeMap<String, [u8; 16]>,
    exporting: BTreeMap<String, String>,
}

pub(in crate::peer_chat) struct FileCommand {
    pub target: Arc<decision::selection::Target>,
    pub intent: FileIntent,
}

pub(in crate::peer_chat) enum FileIntent {
    Import(PathBuf),
    Send {
        object: String,
        revision: u64,
        request: [u8; 16],
    },
    Download {
        event: String,
        paused: bool,
    },
    Export {
        id: String,
        event: String,
        path: PathBuf,
        conflict: Option<String>,
    },
    Retire {
        object: String,
        revision: u64,
    },
    CancelExport {
        id: String,
    },
    ResolveExport {
        id: String,
    },
    DeclineReplace {
        id: String,
    },
    CheckExport {
        id: String,
        discard: bool,
    },
}

impl FilePort {
    pub(super) fn blocks_send(&self, context: &str) -> bool {
        self.unresolved.contains_key(context)
    }
}

impl AppHandle {
    pub fn file_status(&self, target: &PresentedTarget) -> Option<FileStatus> {
        self.scope(&target.offer.scope).ok()?;
        let files = self.port.files.try_lock().ok()?;
        (files.context == target.key()).then(|| files.view.clone())
    }

    pub fn attach_file(&self, target: &PresentedTarget, path: PathBuf) -> Result<()> {
        self.file_action(target, FileIntent::Import(path))
    }

    pub fn send_file(&self, target: &PresentedTarget, file: &FileCard) -> Result<()> {
        let mut request = [0; 16];
        getrandom::fill(&mut request)
            .map_err(|_| anyhow::anyhow!("File request ID unavailable"))?;
        self.file_action(
            target,
            FileIntent::Send {
                object: file.object.clone(),
                revision: file.revision,
                request,
            },
        )
    }

    pub fn download_file(
        &self,
        target: &PresentedTarget,
        row: &HistoryRow,
        paused: bool,
    ) -> Result<()> {
        ensure!(
            row.attachment.is_some() && row.incoming,
            "Показанное вложение изменилось"
        );
        self.file_action(
            target,
            FileIntent::Download {
                event: row.event_id.clone(),
                paused,
            },
        )
    }

    pub fn export_file(
        &self,
        target: &PresentedTarget,
        row: &HistoryRow,
        path: PathBuf,
        conflict: Option<String>,
    ) -> Result<String> {
        ensure!(row.attachment.is_some(), "Показанное вложение изменилось");
        let mut id = [0; 32];
        getrandom::fill(&mut id).map_err(|_| anyhow::anyhow!("Export ID unavailable"))?;
        let id = artifact::hex(&id);
        self.file_action(
            target,
            FileIntent::Export {
                id: id.clone(),
                event: row.event_id.clone(),
                path,
                conflict,
            },
        )?;
        Ok(id)
    }

    pub fn retire_file(&self, target: &PresentedTarget, file: &FileCard) -> Result<()> {
        self.file_action(
            target,
            FileIntent::Retire {
                object: file.object.clone(),
                revision: file.revision,
            },
        )
    }

    pub fn cancel_file_export(&self, target: &PresentedTarget, id: &str) -> Result<()> {
        self.file_action(target, FileIntent::CancelExport { id: id.into() })
    }

    pub fn resolve_file_export(&self, target: &PresentedTarget, id: &str) -> Result<()> {
        self.file_action(target, FileIntent::ResolveExport { id: id.into() })
    }

    pub fn decline_file_replace(&self, target: &PresentedTarget, id: &str) -> Result<()> {
        self.file_action(target, FileIntent::DeclineReplace { id: id.into() })
    }

    pub fn check_file_export(&self, target: &PresentedTarget, id: &str, discard: bool) -> Result<()> {
        self.file_action(target, FileIntent::CheckExport { id: id.into(), discard })
    }

    fn file_action(&self, target: &PresentedTarget, intent: FileIntent) -> Result<()> {
        self.scope(&target.offer.scope)?;
        self.ui.check_open()?;
        ensure!(
            target.frame != 0 && self.ui.prompts.selection.is_current(&target.offer.target),
            "Переписка изменилась"
        );
        let state = self
            .port
            .state
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Представление занято"))?;
        let key = target.key();
        let mut files = self
            .port
            .files
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Действия с файлами заняты"))?;
        ensure!(
            files.input.is_none() && files.context == key,
            "Переписка или действие изменилось"
        );
        match &intent {
            FileIntent::Import(_) => ensure!(
                files.view.supported,
                "Собеседник ещё не подтвердил поддержку файлов"
            ),
            FileIntent::Send {
                object,
                revision,
                request,
            } => {
                ensure!(
                    files.view.supported
                        && files.view.records.iter().any(|file| file.object == *object
                            && file.revision == *revision
                            && file.state == "ready"),
                    "Готовый файл изменился"
                );
                ensure!(
                    state
                        .view
                        .composers
                        .as_ref()
                        .is_some_and(|snapshot| snapshot.available)
                        && state
                            .sends
                            .get(&key)
                            .is_none_or(|send| !send.state.blocks_new_message()
                                && !send.draft_clear_pending)
                        && !files.blocks_send(&key),
                    "Сначала проверьте исходную отправку"
                );
                files.unresolved.insert(key, *request);
            }
            FileIntent::Download { .. } => (),
            FileIntent::Export { id, .. } => {
                ensure!(
                    !files.exporting.contains_key(&key),
                    "Предыдущее сохранение ещё выполняется"
                );
                files.exporting.insert(key, id.clone());
            }
            FileIntent::Retire { object, revision } => ensure!(
                files
                    .view
                    .records
                    .iter()
                    .any(|file| file.object == *object && file.revision == *revision),
                "Локальная копия изменилась"
            ),
            FileIntent::CancelExport { id } => ensure!(
                files.view.action.as_deref() == Some("writing")
                    && files.view.action_id.as_ref() == Some(id),
                "Сохранение уже завершилось"
            ),
            FileIntent::ResolveExport { id } => ensure!(
                files.view.exports.iter().any(|export| export.id == *id),
                "Результат сохранения изменился"
            ),
            FileIntent::DeclineReplace { id } => ensure!(
                files.view.action.as_deref() == Some("conflict")
                    && files.view.action_id.as_ref() == Some(id),
                "Сохранение изменилось"
            ),
            FileIntent::CheckExport { id, discard } => ensure!(
                files.view.exports.iter().any(|export| export.id == *id
                    && if *discard { export.can_discard } else { export.can_check }),
                "Результат сохранения изменился"
            ),
        }
        files.view.action = Some("working".into());
        files.input = Some(FileCommand {
            target: target.offer.target.clone(),
            intent,
        });
        Ok(())
    }
}

impl Port {
    pub(in crate::peer_chat) fn next_file_command(&self) -> Option<FileCommand> {
        self.files.try_lock().ok()?.input.take()
    }

    pub(in crate::peer_chat) fn publish_files(&self, context: String, mut view: FileStatus) {
        if let Ok(mut files) = self.files.lock() {
            if files.context == context {
                view.action = files.view.action.take();
                view.action_id = files.view.action_id.take();
            }
            files.context = context;
            files.view = view;
        }
        (self.repaint)();
    }

    pub(in crate::peer_chat) fn finish_file_export(
        &self,
        context: &str,
        id: &str,
        status: &str,
    ) -> bool {
        let Ok(mut files) = self.files.lock() else {
            return false;
        };
        if files.context != context || files.exporting.get(context).map(String::as_str) != Some(id)
        {
            return false;
        }
        files.exporting.remove(context);
        files.view.action = Some(status.into());
        files.view.action_id = Some(id.into());
        drop(files);
        (self.repaint)();
        true
    }

    pub(in crate::peer_chat) fn reject_unstarted_export(&self, context: &str, id: &str) {
        if let Ok(mut files) = self.files.lock()
            && files.exporting.get(context).map(String::as_str) == Some(id)
        {
            files.exporting.remove(context);
        }
    }

    pub(in crate::peer_chat) fn finish_file_action(
        &self,
        context: &str,
        request: Option<[u8; 16]>,
        settled: bool,
        action: &str,
        action_id: Option<&str>,
    ) {
        if let Ok(mut files) = self.files.lock() {
            if settled && files.unresolved.get(context).copied() == request {
                files.unresolved.remove(context);
            }
            if files.context == context {
                files.view.action = Some(action.into());
                files.view.action_id = action_id.map(str::to_owned);
            }
        }
        (self.repaint)();
    }
}
