//! Ordinary graphical presenter. The shared peer_app owns all account work.
use eframe::egui;
use kilogram_cli::peer_app::*;
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use zeroize::{Zeroize, Zeroizing};
mod draft;
mod ime;
#[cfg(debug_assertions)]
mod qualification;
use draft::Draft;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod contact_status_tests;
#[cfg(test)]
mod unicode_tests;
macro_rules! qualify_widget {
    ($app:expr,$tag:expr,$response:expr) => {
        #[cfg(debug_assertions)]
        if let Some(q) = &mut $app.qualification {
            q.record($tag, &$response);
        }
        #[cfg(not(debug_assertions))]
        let _ = &$response;
    };
}
mod files;
mod account_restore;
mod forwarding;
mod image_decode;
mod image_viewer;
mod groups;
mod disclosure;
mod revisions;
mod draft_persistence;
mod workspace;
mod reading;
mod archive;
mod search;
mod conversation_files;
mod reactions;
mod replies;
mod notifications;
use draft_persistence::DraftAction;

pub(crate) struct Options {
    home: PathBuf,
    helpers: PathBuf,
    relay: Option<String>,
    notification_mode: notifications::Mode,
    notification_probe_cleanup: Option<std::thread::JoinHandle<()>>,
    #[cfg(debug_assertions)]
    qualification: Option<qualification::Prepared>,
}
impl Options {
    pub(crate) fn parse(arguments: &[std::ffi::OsString]) -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        Self::for_executable(arguments, &exe)
    }
    fn for_executable(
        arguments: &[std::ffi::OsString],
        exe: &std::path::Path,
    ) -> Result<Self, String> {
        if !exe.is_absolute() {
            return Err("Неизвестный путь приложения; профиль не выбран".into());
        }
        let helpers = exe
            .parent()
            .ok_or("Не удалось определить папку приложения")?
            .to_path_buf();
        let mut home = None;
        let mut relay = None;
        #[cfg(debug_assertions)]
        let mut qualification_case = None;
        #[cfg(debug_assertions)]
        let mut background_position = None;
        let mut args = arguments.iter();
        while let Some(arg) = args.next() {
            if arg == "--profile" {
                home = Some(PathBuf::from(
                    args.next().ok_or("После --profile нужен абсолютный путь")?,
                ));
            } else if arg == "--relay" {
                relay = Some(
                    args.next()
                        .ok_or("После --relay нужен адрес")?
                        .to_string_lossy()
                        .to_string(),
                );
            } else if arg == "--qualification-background" {
                #[cfg(debug_assertions)]
                {
                    if background_position.is_some() {
                        return Err("Background qualification already selected".into());
                    }
                    let mut position = [0i32; 2];
                    for coordinate in &mut position {
                        *coordinate = args
                            .next()
                            .and_then(|v| v.to_str())
                            .and_then(|v| v.parse().ok())
                            .ok_or("Background qualification needs two offscreen coordinates")?;
                        if !(-1_000_000..=-4096).contains(coordinate) {
                            return Err(
                                "Background coordinates must be bounded and offscreen".into()
                            );
                        }
                    }
                    background_position = Some(position);
                }
                #[cfg(not(debug_assertions))]
                {
                    return Err("Qualification is unavailable in this build".into());
                }
            } else if arg == "--qualification-case" {
                #[cfg(debug_assertions)]
                {
                    qualification_case = Some(PathBuf::from(
                        args.next().ok_or("Qualification case missing")?,
                    ));
                }
                #[cfg(not(debug_assertions))]
                {
                    return Err("Qualification is unavailable in this build".into());
                }
            } else {
                return Err(format!(
                    "Неизвестный параметр запуска: {}",
                    arg.to_string_lossy()
                ));
            }
        }
        let notification_mode = if arguments.is_empty() {
            notifications::Mode::DefaultProfile
        } else {
            notifications::Mode::Disabled
        };
        #[cfg(debug_assertions)]
        let notification_mode = if qualification_case.is_some() && background_position.is_some() {
            match std::env::var("KILOGRAM_GUI_TEST_NOTIFICATIONS").as_deref() {
                Ok("1") => notifications::Mode::Modeled,
                Ok("held-probe") => notifications::Mode::HeldProbe,
                _ => notification_mode,
            }
        } else {
            notification_mode
        };
        let home = if let Some(home) = home {
            if !home.is_absolute() {
                return Err("Путь профиля должен быть абсолютным; данные не изменены".into());
            }
            home
        } else if helpers.file_name().is_some_and(|s| s == "app") {
            helpers
                .parent()
                .ok_or("Неизвестная структура комплекта")?
                .join("profile")
        } else {
            return Err("Запустите Kilogram из папки app готового комплекта. Для отдельного теста укажите --profile с абсолютным путём.".into());
        };
        #[cfg(debug_assertions)]
        if background_position.is_some() && qualification_case.is_none() {
            return Err(
                "Background mode requires an explicit disposable qualification case".into(),
            );
        }
        #[cfg(debug_assertions)]
        let qualification = qualification_case
            .map(|case| qualification::Prepared::load(case, &home, background_position))
            .transpose()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            home,
            helpers,
            relay,
            notification_mode,
            notification_probe_cleanup: None,
            #[cfg(debug_assertions)]
            qualification,
        })
    }
    pub(crate) fn prepare_notifications(self) -> Self {
        #[cfg(windows)]
        let mut options = self;
        #[cfg(not(windows))]
        let options = self;
        #[cfg(windows)]
        if options.notification_mode == notifications::Mode::DefaultProfile {
            let home = options.home.clone();
            let (outcome, probe) = notifications::bounded_probe(move || {
                kilogram_windows_notifications::probe_window(&home).ok()
            });
            options.notification_probe_cleanup = probe;
            options.notification_mode = match outcome {
                Some(true) if kilogram_windows_notifications::bind_window().is_ok() => notifications::Mode::Registered,
                Some(false) => notifications::Mode::Disabled,
                _ => notifications::Mode::Unavailable,
            };
        }
        #[cfg(all(windows, debug_assertions))]
        if options.notification_mode == notifications::Mode::HeldProbe {
            let entered = options.home.with_file_name("notification-probe-entered");
            let release = options.home.with_file_name("notification-probe-release");
            let returned = options.home.with_file_name("notification-probe-returned");
            let (outcome, probe) = notifications::bounded_probe(move || {
                std::fs::write(entered, b"entered").ok()?;
                let until = std::time::Instant::now() + Duration::from_secs(25);
                while !release.is_file() && std::time::Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(20));
                }
                std::fs::write(returned, b"returned").ok()?;
                Some(true)
            });
            options.notification_probe_cleanup = probe;
            options.notification_mode = match outcome {
                Some(true) => notifications::Mode::Modeled,
                _ => notifications::Mode::Unavailable,
            };
        }
        options
    }
    pub(crate) fn configure_native(&self, native: &mut eframe::NativeOptions) {
        #[cfg(debug_assertions)]
        if let Some(position) = self
            .qualification
            .as_ref()
            .and_then(|q| q.background_position())
        {
            // Eframe 0.33.3 forcibly shows the first rendered frame. Keep a
            // drawable offscreen viewport and winit's non-activating first show.
            // Fully hiding this backend stalled the required GPU readback.
            native.viewport = native
                .viewport
                .clone()
                .with_active(false)
                .with_visible(false)
                .with_taskbar(false)
                .with_position([position[0] as f32, position[1] as f32]);
            if std::env::var_os("KILOGRAM_TEST_IMAGE_NARROW").is_some_and(|value| value == "1") {
                native.viewport = native.viewport.clone().with_inner_size([680.0, 520.0]);
            }
            native.centered = false;
        }
        #[cfg(not(debug_assertions))]
        let _ = native;
    }
}
#[derive(Default)]
struct History {
    rows: VecDeque<HistoryRow>,
    continuation: Option<PageRef>,
    loaded: bool,
    loading: bool,
    problem: Option<String>,
    last_background: Option<u64>,
    last_query: Option<u64>,
    reset_on_page: bool,
}
impl History {
    fn apply(&mut self, batch: &HistoryBatch) -> Result<bool, String> {
        if batch.background && self.last_background.is_some_and(|id| id >= batch.id) {
            return Ok(false);
        }
        if !batch.background && self.last_query == Some(batch.id) {
            return Ok(false);
        }
        if let Some(problem) = &batch.problem {
            self.problem = Some(problem.clone());
            self.loading = false;
            self.last_query = Some(batch.id);
            return Ok(true);
        }
        // Validate the entire batch before changing the bounded model.
        for row in &batch.rows {
            if let Some(old) = self.rows.iter().find(|r| r.event_id == row.event_id) {
                let unchanged = match (&old.original_digest, &row.original_digest) {
                    (Some(old), Some(current)) => old == current,
                    _ => old.text == row.text,
                };
                if !unchanged
                    || old.request_id != row.request_id
                    || old.role != row.role
                    || old.ordinal != row.ordinal
                {
                    return Err("Сохранённое сообщение изменилось; история не объединена".into());
                }
            }
        }
        let mut rows = if !batch.background && self.reset_on_page {
            VecDeque::new()
        } else {
            self.rows.clone()
        };
        for row in &batch.rows {
            if let Some(old) = rows.iter_mut().find(|r| r.event_id == row.event_id) {
                if row.projection_generation >= old.projection_generation {
                    old.version.clone_from(&row.version);
                    old.edit.clone_from(&row.edit);
                    old.reply = row.reply;
                    old.projection_generation = row.projection_generation;
                    if row.reading_point.is_some() { old.reading_point = row.reading_point; }
                }
            } else if !row.projection_update {
                rows.push_back(row.clone());
            }
        }
        while rows.len() > 64 {
            rows.pop_front();
        }
        self.rows = rows;
        if !batch.background {
            self.continuation = batch.continuation.clone();
            self.loaded = true;
            self.loading = false;
            self.last_query = Some(batch.id);
            self.reset_on_page = false;
        } else {
            self.last_background = Some(batch.id);
        }
        Ok(true)
    }
}
pub(crate) struct AccountDesktopApp {
    handle: Option<AppHandle>,
    view: Option<AccountView>,
    view_ack_pending: bool,
    frame: u64,
    target: Option<PresentedTarget>,
    file_picker: Option<files::Picker>,
    file_export: Option<files::ExportSelection>,
    forwarding: forwarding::ForwardUi,
    image_viewer: image_viewer::ImageViewer,
    notifications: notifications::NotificationUi,
    decision: Option<PresentedDecision>,
    cancel: Option<PresentedCancel>,
    drawn_cancel: Option<CancelOffer>,
    // Frozen once at RawInput ingress; layout retries cannot grant that input
    // authority over a newly received view or a newly presented card.
    gesture_target: Option<PresentedTarget>,
    gesture_decision: Option<PresentedDecision>,
    gesture_cancel: Option<PresentedCancel>,
    input_consumed: bool,
    active: Option<String>,
    groups: groups::GroupUi,
    revisions: revisions::RevisionUi,
    drafts: BTreeMap<String, Draft>,
    unbound: Draft,
    history: BTreeMap<String, History>,
    reading: reading::ReadingUi,
    search: search::SearchUi,
    conversation_files: conversation_files::ConversationFilesUi,
    replies: replies::ReplyUi,
    reactions: reactions::ReactionUi,
    pending: BTreeMap<String, SendPresentation>,
    contact_rects: Vec<(egui::Rect, egui::LayerId, ChoiceRef)>,
    displayed_contacts: Vec<String>,
    drawn_contacts: Vec<String>,
    pointer_selected: Option<String>,
    last_editor: Option<String>,
    ime: ime::Composition,
    navigation_epoch: u64,
    add_open: bool,
    scope_invite_open: bool,
    scope_alias: String,
    scope_name: String,
    scope_invitation: Zeroizing<String>,
    scope_device_invitation: Zeroizing<String>,
    scope_recovery_open: bool,
    scope_recovery_receipt: Option<(u64, bool)>,
    recovery_discovery_action: Option<u64>,
    account_restore: account_restore::Wizard,
    disclosure: disclosure::Panel,
    details_open: bool,
    archive: archive::ArchiveUi,
    scope_recovery_package: String,
    scope_recovery_witness: String,
    scope_recovery_passphrase: account_restore::SecretEntry,
    add_label: String,
    add_invite: Zeroizing<String>,
    decision_open: bool,
    help_open: bool,
    secret: Option<RecoveryWords>,
    reveal: bool,
    saved: bool,
    close_prompt: bool,
    closing: bool,
    exit_requested: bool,
    close_report: Option<CloseReport>,
    problem: Option<String>,
    outcome: Arc<AtomicBool>,
    send_key: bool,
    selection_input: bool,
    composer_at_ingress: bool,
    close_return: Option<ChoiceRef>,
    composer_focus: Option<(String, u64)>,
    draft_action: Option<DraftAction>,
    draft_close: Option<DraftTicket>,
    draft_close_error: Option<String>,
    draft_close_reconciling: bool,
    close_after_draft_action: bool,
    draft_flush_confirmed: bool,
    draft_explicit_unsaved: bool,
    #[cfg(debug_assertions)]
    qualification: Option<qualification::Qualification>,
}
impl AccountDesktopApp {
    pub(crate) fn new(
        cc: &eframe::CreationContext<'_>,
        options: Result<Options, String>,
        outcome: Arc<AtomicBool>,
    ) -> Self {
        let notification_mode = options.as_ref().map_or(notifications::Mode::Disabled, |o| o.notification_mode);
        cc.egui_ctx.style_mut(|style| {
            style
                .text_styles
                .insert(egui::TextStyle::Body, egui::FontId::proportional(16.0));
            style
                .text_styles
                .insert(egui::TextStyle::Button, egui::FontId::proportional(16.0));
            style
                .text_styles
                .insert(egui::TextStyle::Heading, egui::FontId::proportional(24.0));
            style
                .text_styles
                .insert(egui::TextStyle::Small, egui::FontId::proportional(13.0));
            style.spacing.button_padding = egui::vec2(10.0, 6.0);
            style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        });
        #[cfg(debug_assertions)]
        let mut options = options;
        #[cfg(debug_assertions)]
        let qualification = match options
            .as_mut()
            .ok()
            .and_then(|o| o.qualification.take())
            .map(|prepared| qualification::Qualification::start(prepared, cc.egui_ctx.clone()))
            .transpose()
        {
            Ok(q) => q,
            Err(e) => {
                options = Err(e.to_string());
                None
            }
        };
        let profile = options.as_ref().ok().map(|options| options.home.clone());
        let repaint = cc.egui_ctx.clone();
        let mut notification_probe_cleanup = None;
        let opened = options.and_then(|o| {
            notification_probe_cleanup = o.notification_probe_cleanup;
            AppHandle::open(
                OpenOptions {
                    home: o.home,
                    helper_directory: o.helpers,
                    relay: o.relay,
                    #[cfg(debug_assertions)]
                    qualification: qualification.is_some(),
                },
                Arc::new(move || repaint.request_repaint()),
            )
            .map_err(|e| e.to_string())
        });
        let (handle, problem) = match opened {
            Ok(h) => (Some(h), None),
            Err(e) => (None, Some(e)),
        };
        let mut app = Self::shell(handle, problem, outcome);
        if let Some(profile) = profile { app.account_restore.set_profile(profile); }
        app.notifications.configure(notification_mode, notification_probe_cleanup, cc);
        #[cfg(debug_assertions)]
        {
            app.qualification = qualification;
        }
        app
    }
    fn shell(handle: Option<AppHandle>, problem: Option<String>, outcome: Arc<AtomicBool>) -> Self {
        Self {
            handle,
            view: None,
            view_ack_pending: false,
            frame: 0,
            target: None,
            file_picker: None,
            file_export: None,
            decision: None,
            cancel: None,
            drawn_cancel: None,
            gesture_target: None,
            gesture_decision: None,
            gesture_cancel: None,
            input_consumed: false,
            active: None,
            groups: groups::GroupUi::default(),
            revisions: revisions::RevisionUi::default(),
            drafts: BTreeMap::new(),
            unbound: Draft::default(),
            history: BTreeMap::new(),
            reading: reading::ReadingUi::default(),
            search: search::SearchUi::default(),
            conversation_files: conversation_files::ConversationFilesUi::default(),
            replies: replies::ReplyUi::default(),
            forwarding: forwarding::ForwardUi::default(),
            image_viewer: image_viewer::ImageViewer::default(),
            notifications: notifications::NotificationUi::default(),
            reactions: reactions::ReactionUi::default(),
            pending: BTreeMap::new(),
            contact_rects: Vec::new(),
            displayed_contacts: Vec::new(),
            drawn_contacts: Vec::new(),
            pointer_selected: None,
            last_editor: None,
            ime: ime::Composition::default(),
            navigation_epoch: 0,
            add_open: false,
            scope_invite_open: false,
            scope_alias: String::new(),
            scope_name: String::new(),
            scope_invitation: Zeroizing::new(String::new()),
            scope_device_invitation: Zeroizing::new(String::new()),
            scope_recovery_open: false,
            scope_recovery_receipt: None,
            recovery_discovery_action: None,
            account_restore: account_restore::Wizard::default(),
            disclosure: disclosure::Panel::default(),
            details_open: false,
            archive: archive::ArchiveUi::default(),
            scope_recovery_package: String::new(),
            scope_recovery_witness: String::new(),
            scope_recovery_passphrase: account_restore::SecretEntry::default(),
            add_label: String::new(),
            add_invite: Zeroizing::new(String::new()),
            decision_open: false,
            help_open: false,
            secret: None,
            reveal: false,
            saved: false,
            close_prompt: false,
            closing: false,
            exit_requested: false,
            close_report: None,
            problem,
            outcome,
            send_key: false,
            selection_input: false,
            composer_at_ingress: false,
            close_return: None,
            composer_focus: None,
            draft_action: None,
            draft_close: None,
            draft_close_error: None,
            draft_close_reconciling: false,
            close_after_draft_action: false,
            draft_flush_confirmed: false,
            draft_explicit_unsaved: false,
            #[cfg(debug_assertions)]
            qualification: None,
        }
    }
    fn choose(&mut self, choice: &ChoiceRef) {
        self.groups.reset_selection();
        self.advance_navigation();
        self.composer_focus = None;
        self.decision_open = false;
        self.input_consumed = true;
        self.selection_input = true;
        self.target = None;
        self.decision = None;
        self.gesture_target = None;
        self.gesture_decision = None;
        self.active = None;
        if let Some(handle) = &self.handle
            && let Err(e) = handle.choose(choice)
        {
            self.problem = Some(e.to_string());
        }
    }
    fn receive(&mut self, ctx: &egui::Context) {
        let Some(handle) = self.handle.as_mut() else {
            return;
        };
        if self.secret.is_none() {
            self.secret = handle.take_recovery_words();
        }
        if let Some(report) = handle.poll_closed() {
            let success = report.clean();
            #[cfg(debug_assertions)]
            let success = success && self.qualification.as_ref().is_none_or(|q| !q.failed());
            self.outcome.store(success, Ordering::Release);
            self.close_report = Some(report);
        }
        if let Some(view) = handle.view() {
            if self.view_ack_pending
                || self.view.as_ref().is_none_or(|v| v.revision != view.revision)
            {
                self.view_ack_pending = false;
                if view.problem.is_some()
                    && self.view.as_ref().and_then(|v| v.problem.as_ref()) != view.problem.as_ref()
                {
                    self.problem = view.problem.clone();
                }
                if let Some(previous) = &self.view {
                    for conversation in view.contacts.iter().flat_map(|contact| &contact.conversations) {
                        if conversation.history_segment == 0 {
                            continue;
                        }
                        let context = conversation.choice.key();
                        let changed = previous.contacts.iter().flat_map(|contact| &contact.conversations)
                            .any(|old| old.choice.key() == context
                                && old.history_segment < conversation.history_segment);
                        if changed {
                            self.history.remove(&context);
                            if self.active.as_ref() == Some(&context) {
                                self.reading.normal_history();
                            }
                        }
                    }
                }
                for batch in &view.history {
                    let history = self.history.entry(batch.context.clone()).or_default();
                    match history.apply(batch) {
                        Ok(new) => {
                            if new { self.reading.refresh_parked_direct(batch); }
                            #[cfg(debug_assertions)]
                            if new && let Some(q) = &self.qualification {
                                q.applied(batch, self.active.as_ref() == Some(&batch.context));
                            }
                            #[cfg(not(debug_assertions))]
                            let _ = new;
                            match handle.acknowledge_history(batch) {
                                Ok(updated) => self.view_ack_pending |= !updated,
                                Err(e) => self.problem = Some(e.to_string()),
                            }
                        }
                        Err(e) => self.problem = Some(e),
                    }
                }
                for receipt in &view.receipts {
                    if receipt.completed {
                        self.disclosure.completed(receipt.id);
                        if self.recovery_discovery_action == Some(receipt.id) {
                            self.recovery_discovery_action = None;
                        }
                        if self.scope_recovery_receipt.is_some_and(|(id, _)| id == receipt.id) {
                            self.scope_recovery_receipt = receipt.problem.is_none().then_some((receipt.id, true));
                        }
                    }
                    if !receipt.completed {
                        continue;
                    }
                    if let Some(send) = &receipt.send {
                        Self::observe_send(
                            &mut self.pending,
                            &mut self.drafts,
                            &send.reference,
                            &send.state,
                            send.protected,
                            send.draft_clear_pending,
                            false,
                        );
                    }
                    if let Some(problem) = &receipt.problem {
                        self.problem = Some(problem.clone());
                    }
                    match handle.acknowledge_receipt(receipt) {
                        Ok(updated) => self.view_ack_pending |= !updated,
                        Err(e) => self.problem = Some(e.to_string()),
                    }
                }
                for pending in &view.pending {
                    let capacity = view.composers.as_ref().map_or(8, |snapshot| snapshot.context_capacity);
                    let adopt = self.pending.len() < capacity;
                    Self::observe_send(
                        &mut self.pending,
                        &mut self.drafts,
                        &pending.reference,
                        &pending.state,
                        None,
                        pending.draft_clear_pending,
                        adopt,
                    );
                }
                let active = view.selected.as_ref().map(TargetOffer::key);
                let changed = self.active != active;
                let decision_finished = self.view.as_ref().is_some_and(|v| v.decision.is_some())
                    && view.decision.is_none();
                if changed {
                    self.advance_navigation();
                }
                if changed || decision_finished {
                    self.composer_focus = active.clone().map(|key| (key, self.navigation_epoch));
                }
                self.active = active;
                if view.lifecycle == Lifecycle::MigrationReview {
                    self.decision_open = true;
                }
                self.view = Some(view);
                ctx.request_repaint();
            }
        }
        if self.view_ack_pending {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
    fn observe_send(
        pending: &mut BTreeMap<String, SendPresentation>,
        drafts: &mut BTreeMap<String, Draft>,
        reference: &SendRef,
        state: &SendState,
        protected: Option<bool>,
        draft_clear_pending: bool,
        adopt: bool,
    ) {
        let key = reference.context_key();
        // A stored predecessor or a late action receipt is not the current
        // draft's operation. On reopen only an empty slot adopts a projection.
        if adopt && !pending.contains_key(&key) {
            pending.insert(
                key.clone(),
                SendPresentation::new(reference.clone(), state.clone()),
            );
        }
        let Some(current) = pending.get_mut(&key) else {
            return;
        };
        let update = SendUpdate {
            reference: reference.clone(),
            state: state.clone(),
            protected,
            event_id: None,
            draft_clear_pending,
        };
        if let Some(revision) = current.observe(&update) {
            if let Some(draft) = drafts.get_mut(&key) {
                if !draft.persistence_expected {
                    draft.clear_revision(revision);
                }
            }
        }
    }
    fn initiate_close(&mut self) {
        if self.account_restore.busy() { return; }
        if !self.draft_flush_confirmed && !self.draft_explicit_unsaved && self.has_dirty_drafts() {
            self.start_close_save();
            return;
        }
        self.composer_focus = None;
        self.ime.clear();
        self.cancel = None;
        self.gesture_cancel = None;
        self.drawn_cancel = None;
        self.target = None;
        self.decision = None;
        self.gesture_target = None;
        self.gesture_decision = None;
        self.closing = true;
        self.notifications.stop(&self.handle);
        if self.close_report.is_some() {
            self.exit_requested = true;
        }
        self.close_prompt = false;
        self.secret = None;
        self.account_restore.clear_words();
        drop(self.scope_recovery_passphrase.take());
        self.add_invite.zeroize();
        self.search = search::SearchUi::default();
        self.conversation_files = conversation_files::ConversationFilesUi::default();
        if let Some(handle) = &self.handle {
            handle.search_select(None);
            if self.draft_explicit_unsaved {
                handle.begin_close_without_draft_guarantee();
            } else {
                handle.begin_close();
            }
        }
    }
    fn send(&mut self) {
        if self.input_consumed || self.closing || self.close_prompt {
            return;
        }
        self.input_consumed = true;
        let Some(key) = self.active.clone() else {
            self.problem = Some("Текст остаётся в черновике без адресата".into());
            return;
        };
        let Some(target) = self.gesture_target.as_ref().filter(|t| t.key() == key) else {
            return;
        };
        if self
            .pending
            .get(&key)
            .is_some_and(SendPresentation::blocks_new_message)
        {
            self.problem = Some("Сначала проверьте исходную отправку; повтор не создан".into());
            return;
        }
        let Some(draft) = self.drafts.get(&key) else {
            return;
        };
        if draft.is_empty() {
            return; // A second Enter after the durable clear is an ordinary no-op.
        }
        if let Some(handle) = &self.handle {
            match handle.send_value(target, draft.revision, draft.text.clone(), draft.reply) {
                Ok(reference) => {
                    self.pending
                        .insert(key, SendPresentation::new(reference, SendState::Checking));
                }
                Err(e) => self.problem = Some(e.to_string()),
            }
        }
    }
    fn advance_navigation(&mut self) {
        self.archive.cancel(self.handle.as_ref());
        self.notifications.cancel_navigation(self.handle.as_ref());
        if let Some(handle) = &self.handle {
            handle.notification_visibility(None);
        }
        self.details_open = false;
        if let Some(next) = self.navigation_epoch.checked_add(1) {
            self.navigation_epoch = next;
        } else {
            self.initiate_close();
        }
    }
    fn help_panel(&mut self, ctx: &egui::Context) -> Option<egui::Response> {
        if !self.help_open {
            return None;
        }
        let mut open = true;
        let mut close_response = None;
        egui::Window::new("Помощь и состояние").id(egui::Id::new("account-help")).open(&mut open).show(ctx,|ui|{
            ui.label("Добавьте человека одной ссылкой-приглашением. Имя контакта видно только вам.");
            ui.label("Новая переписка и новые условия разрешения требуют отдельного явного решения. Открытие помощи или истории ничего не разрешает.");
            ui.label("Enter отправляет сообщение, Shift+Enter добавляет строку. Текст, начинающийся с /, остаётся обычным сообщением.");
            ui.label("В очереди — сохранено на этом устройстве. На устройстве собеседника — доставка подтверждена, но прочтение неизвестно.");
            ui.label("После возврата связи сохранённые отправки доставляются автоматически. При неопределённом исходе проверяйте прежнюю отправку кнопкой в чате.");
            if let Some(view)=&self.view {ui.separator();ui.label(safe(&view.notice));
                ui.collapsing("Данные для сверки аккаунта",|ui|{if let Some(account)=&view.account{ui.label(format!("Ваш аккаунт: {account}"));}for contact in &view.contacts{if let Some(account)=&contact.peer_account{ui.label(format!("{}: {account}",safe(&contact.label)));}}});
            }
            let close=ui.button("Закрыть подсказку");qualify_widget!(self,"help-close",close);
            if close.clicked(){self.input_consumed=true;}
            close_response=Some(close);
        });
        self.help_open = open && !close_response.as_ref().is_some_and(|r| r.clicked());
        close_response
    }
    fn sidebar(&mut self, ctx: &egui::Context, view: &AccountView) {
        let mut rectangles = Vec::new();
        egui::SidePanel::left("contacts")
            .default_width(216.0)
            .width_range(170.0..=260.0)
            .show(ctx, |ui| {
                ui.heading("Чаты");
                if self.account_restore.kit_reminder(view) {
                    let reminder = ui.button("Сохраните новый комплект");
                    qualify_widget!(self, "account-recovery-update-kit", reminder);
                    if reminder.clicked() { self.open_scope_recovery(ctx); }
                }
                let creation = ui.menu_button("Создать…", |ui| {
                let add = ui.add_enabled(
                    !self.closing && view.contacts.len() < 4,
                    egui::Button::new("+ Добавить"),
                );
                qualify_widget!(self, "add-open", add);
                if add.clicked() {
                    ui.close();
                    self.input_consumed = true;
                    self.add_open = true;
                    self.decision_open = false;
                    self.decision = None;
                    self.gesture_decision = None;
                    if let Some(handle) = &self.handle {
                        handle.hide_decision();
                    }
                }
                if view.contacts.len() >= 4 {
                    ui.small("В этой версии — до4 контактов");
                }
                if view.scoped_available {
                    let invite = ui.add_enabled(!self.closing && (view.contacts.len() < 4 || !view.scoped_invites.is_empty()),
                        egui::Button::new("Контекстное приглашение"));
                    qualify_widget!(self, "scope-invite-open", invite);
                    if invite.clicked() {
                        ui.close();
                        self.scope_invite_open = true;
                        self.add_open = false;
                        self.input_consumed = true;
                    }
                }
                    self.group_creation(ui);
                });
                qualify_widget!(self, "conversation-create-menu", creation.response);
                ui.separator();
                egui::TopBottomPanel::bottom("conversation-nav-footer")
                    .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 4)))
                    .default_height(59.0)
                    .show_inside(ui, |ui| {
                let unbound = ui.add_enabled(
                    !self.closing && !self.close_prompt,
                    egui::Button::new(if self.unbound.is_empty() {
                        "Черновик без адресата"
                    } else {
                        "Есть черновик без адресата"
                    }),
                );
                qualify_widget!(self, "unbound-open", unbound);
                if unbound.clicked() {
                    self.groups.reset_selection();
                    self.advance_navigation();
                    self.input_consumed = true;
                    self.selection_input = true;
                    self.active = None;
                    self.target = None;
                    self.gesture_target = None;
                    self.decision = None;
                    self.gesture_decision = None;
                    self.ime.clear();
                    if let Some(handle) = &self.handle {
                        if let Err(e) = handle.show_unbound() {
                            self.problem = Some(e.to_string());
                        }
                    }
                }
                        if view.scoped_available {
                            let recovery = ui.add_enabled(
                                !self.closing, egui::Button::new("Восстановление аккаунта").small());
                            qualify_widget!(self, "scope-recovery-open", recovery);
                            if recovery.clicked() { self.open_scope_recovery(ctx); }
                        }
                    });
                egui::ScrollArea::vertical()
                    .id_salt("conversation-navigation")
                    .auto_shrink([false, false])
                    .scroll_source(egui::scroll_area::ScrollSource::SCROLL_BAR
                        | egui::scroll_area::ScrollSource::MOUSE_WHEEL)
                    .show(ui, |ui| {
                if let Some(catalogue) = &view.recovered_catalogue {
                    account_restore::show_recovery_catalogue(ui, catalogue);
                    ui.separator();
                }
                if let Some(invitation) = &view.invitation {
                    ui.label(format!(
                        "Приглашение для {}",
                        safe(view.invitation_label.as_deref().unwrap_or("собеседника"))
                    ));
                    let copy = ui
                        .push_id(
                            (
                                "copy-invitation",
                                &view.invitation_for,
                                blake3::hash(invitation.as_bytes()),
                            ),
                            |ui| ui.button("Скопировать приглашение"),
                        )
                        .inner;
                    qualify_widget!(self, "copy-invitation", copy);
                    if copy.clicked() {
                        #[cfg(debug_assertions)]
                        let private_channel = self.qualification.as_ref().is_some_and(|q| {
                            q.copied(invitation.as_str());
                            true
                        });
                        #[cfg(not(debug_assertions))]
                        let private_channel = false;
                        invitation_clipboard(ui.ctx(), invitation.as_str(), private_channel);
                    }
                    ui.small("Отправьте одну ссылку собеседнику");
                    ui.separator();
                }
                if !view.contacts.is_empty() {
                    workspace::section(ui, "Личные");
                }
                for contact in &view.contacts {
                    ui.push_id(&contact.relationship, |ui| {
                        let unread = self.reading.badge(contact.conversations.iter().map(|c| c.choice.reading_target()));
                        let label = if !unread.is_empty() {
                            format!("{}  · {unread}", safe(&contact.label))
                        } else {
                            safe(&contact.label)
                        };
                        let width = ui.available_width();
                        if let Some(conversation) = contact.conversations.first() {
                            let key = conversation.choice.key();
                            let response = ui
                                .push_id(("choice", &key, conversation.choice.generation()), |ui| {
                                    ui.add_enabled(
                                        !self.closing
                                            && !self.close_prompt
                                            && self.displayed_contacts.contains(&key),
                                        workspace::navigation_row(
                                            &label, self.active.as_ref() == Some(&key), width),
                                    )
                                })
                                .inner;
                            qualify_widget!(
                                self,
                                format!("contact:{}", contact.relationship),
                                response
                            );
                            if ui.is_rect_visible(response.rect) {
                                self.drawn_contacts.push(key.clone());
                            }
                            rectangles.push((
                                response.rect,
                                response.layer_id,
                                conversation.choice.clone(),
                            ));
                            if response.clicked() {
                                self.groups.reset_selection();
                                if self.pointer_selected.as_ref() != Some(&key) {
                                    self.choose(&conversation.choice);
                                }
                                self.pointer_selected = None;
                            }
                            let extra_conversations = contact.conversations.iter().enumerate()
                                .skip(1)
                                .filter(|(_, other)| {
                                    conversation.scoped || other.has_history || self.history
                                        .get(&other.choice.key()).is_some_and(|h| !h.rows.is_empty())
                                })
                                .collect::<Vec<_>>();
                            if !extra_conversations.is_empty() {
                                let extra = ui.collapsing(
                                    if conversation.scoped {
                                        "Другие переписки с контактом"
                                    } else {
                                        "Дополнительная история"
                                    },
                                    |ui| {
                                      for (index, second) in extra_conversations {
                                        let key = second.choice.key();
                                        let label = if conversation.scoped { safe(second.choice.label()) }
                                            else { "Открыть вторую переписку".into() };
                                        let badge = self.reading.badge([second.choice.reading_target()]);
                                        let label = if badge.is_empty() { label } else { format!("{label}  · {badge}") };
                                        let response = ui
                                            .push_id(
                                                ("choice", &key, second.choice.generation()),
                                                |ui| {
                                                    ui.add_enabled(
                                                        !self.closing
                                                            && !self.close_prompt
                                                            && self
                                                                .displayed_contacts
                                                                .contains(&key),
                                                        egui::Button::new(label).small().selected(self.active.as_ref() == Some(&key)),
                                                    )
                                                },
                                            )
                                            .inner;
                                        qualify_widget!(
                                            self,
                                            if index == 1 {
                                                format!("secondary:{}", contact.relationship)
                                            } else {
                                                format!("secondary:{}:{index}", contact.relationship)
                                            },
                                            response
                                        );
                                        if ui.is_rect_visible(response.rect) {
                                            self.drawn_contacts.push(key.clone());
                                        }
                                        rectangles.push((
                                            response.rect,
                                            response.layer_id,
                                            second.choice.clone(),
                                        ));
                                        if response.clicked() {
                                            self.groups.reset_selection();
                                            if self.pointer_selected.as_ref() != Some(&key) {
                                                self.choose(&second.choice);
                                            }
                                            self.pointer_selected = None;
                                        }
                                      }
                                    },
                                );
                                qualify_widget!(
                                    self,
                                    format!("secondary-toggle:{}", contact.relationship),
                                    extra.header_response
                                );
                            }
                        } else {
                            let response = ui.add_enabled(
                                !self.closing
                                    && !self.close_prompt
                                    && self
                                        .displayed_contacts
                                        .contains(&format!("contact:{}", contact.relationship)),
                                workspace::navigation_row(
                                    &label, view.focused_contact.as_ref() == Some(&contact.relationship), width),
                            );
                            if ui.is_rect_visible(response.rect) {
                                self.drawn_contacts
                                    .push(format!("contact:{}", contact.relationship));
                            }
                            qualify_widget!(
                                self,
                                format!("contact:{}", contact.relationship),
                                response
                            );
                            if response.clicked() {
                                self.advance_navigation();
                                self.target = None;
                                self.decision = None;
                                self.gesture_target = None;
                                self.gesture_decision = None;
                                self.active = None;
                                self.selection_input = true;
                                self.decision_open = true;
                                if let Some(handle) = &self.handle
                                    && let Err(e) = handle.focus_contact(&contact.reference)
                                {
                                    self.problem = Some(e.to_string());
                                }
                            }
                        }
                        let summary = contact.setup_label(view.network_waiting);
                        let status = ui.small(if contact.conversations.iter().skip(1).any(|c| c.has_history) {
                            format!("Основная: {summary}")
                        } else { summary.to_owned() });
                        qualify_widget!(self, format!("contact-status:{}", contact.relationship), status);
                        if let Some(offer) = &contact.cancel {
                            let response = cancel_button(
                                ui,
                                offer.generation(),
                                self.gesture_cancel
                                    .as_ref()
                                    .map(PresentedCancel::generation),
                                self.closing
                                    || self.close_prompt
                                    || self.input_consumed
                                    || self.help_open
                                    || self.add_open,
                            );
                            qualify_widget!(self, "cancel-invitation", response);
                            if ui.is_rect_visible(response.rect) {
                                self.drawn_cancel = Some(offer.clone());
                            }
                            if response.clicked()
                                && let (Some(handle), Some(shown)) =
                                    (&self.handle, &self.gesture_cancel)
                            {
                                self.input_consumed = true;
                                match handle.cancel_unresolved(shown) {
                                    Ok(_) => {
                                        self.decision = None;
                                        self.gesture_decision = None;
                                        self.decision_open = false;
                                    }
                                    Err(e) => self.problem = Some(e.to_string()),
                                }
                            }
                        }
                    });
                    ui.add_space(3.0);
                }
                ui.separator();
                if view.decision.is_some() || view.contacts.iter().any(|c| c.needs_decision) {
                    let response = ui.button("Требуется ваше решение");
                    qualify_widget!(self, "decision-open", response);
                    if response.clicked() {
                        if view.decision.is_none()
                            && let Some(contact) = view.contacts.iter().find(|c| c.needs_decision)
                            && let Some(handle) = &self.handle
                        {
                            if let Err(e) = handle.focus_contact(&contact.reference) {
                                self.problem = Some(e.to_string());
                            }
                        }
                        self.decision_open = true;
                    }
                }
                self.group_sidebar(ui);
                });
            });
        self.contact_rects = rectangles;
        self.scoped_invitation(ctx, view);
        self.scoped_recovery(ctx, view);
    }

    fn open_scope_recovery(&mut self, ctx: &egui::Context) {
        self.scope_recovery_open = true;
        self.ime.clear();
        ctx.memory_mut(|memory| {
            if let Some(editor) = memory.focused() {
                memory.surrender_focus(editor);
            }
        });
    }

    fn scoped_recovery(&mut self, ctx: &egui::Context, view: &AccountView) {
        if !self.scope_recovery_open || self.closing { return; }
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::new("scope-recovery")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 48.0).clamp(280.0, 480.0));
            ui.heading("Подготовить комплект восстановления");
            let _form = egui::ScrollArea::vertical().max_height((ctx.content_rect().height() - 120.0).max(200.0))
                .show(ui, |ui| {
                self.prepare_words(ui, view);
                if let Some(settings) = &view.recovery_discovery {
                    if !settings.preparations.is_empty() {
                        ui.separator();
                        ui.small("Для восстановления связи подтвердите подготовку на обоих устройствах, пока они доступны.");
                        for item in &settings.preparations {
                            self.prepare_recovery_contact(ui, view, item);
                        }
                        ui.separator();
                    }
                    for room in &settings.rooms {
                        ui.separator();
                        self.prepare_recovery_room(ui, room, settings.generation);
                    }
                    for room in &settings.room_replacements {
                        ui.separator();
                        self.restore_recovery_room(ui, room, settings.generation);
                    }
                    if settings.enabled && settings.unavailable {
                        ui.small("Сетевой поиск недоступен. Можно продолжать обычную переписку.");
                    }
                    ui.small("Сетевой поиск подготовленных связей использует общие узлы. Они могут видеть IP-адрес, время и частоту запросов.");
                    let text = if settings.enabled { "Остановить сетевой поиск" } else { "Разрешить сетевой поиск" };
                    let choice = ui.add_enabled(self.recovery_discovery_action.is_none(), egui::Button::new(text));
                    qualify_widget!(self, "recovery-network-permission", choice);
                    if choice.clicked() && let Some(handle) = &self.handle {
                        match handle.recovery_discovery(settings.generation, !settings.enabled) {
                            Ok(action) => self.recovery_discovery_action = Some(action),
                            Err(error) => self.problem = Some(error.to_string()),
                        }
                    }
                    for contact in &settings.contacts {
                        let label = view.contacts.iter()
                            .find(|entry| entry.relationship == contact.card)
                            .map(|entry| safe(&entry.label))
                            .or_else(|| {
                                view.recovered_catalogue.as_ref()?.contacts.iter()
                                    .find(|entry| entry.slot == Some(contact.slot))
                                    .map(|entry| safe(&entry.label))
                            })
                            .unwrap_or_else(|| format!("Контакт {}", contact.slot + 1));
                        let mut allowed = contact.allowed;
                        let choice = ui.push_id((&contact.card, settings.generation), |ui| {
                            ui.add_enabled(
                                self.recovery_discovery_action.is_none(),
                                egui::Checkbox::new(&mut allowed, label),
                            )
                        }).inner;
                        qualify_widget!(self, format!("recovery-contact-permission-{}", contact.slot), choice);
                        if choice.changed() && let Some(handle) = &self.handle {
                            match handle.recovery_contact_permission(settings.generation, allowed, contact.scope) {
                                Ok(action) => self.recovery_discovery_action = Some(action),
                                Err(error) => self.problem = Some(error.to_string()),
                            }
                        }
                        if let Some(state) = contact.refusal_state.as_deref() {
                            let message = match state {
                                "both-refused" => "Обе стороны остановили эту смену устройства.",
                                "peer-refused" => "Собеседник остановил смену. Подтвердите остановку на этом устройстве.",
                                "peer-committed" => "Смена записана у собеседника. Обмен пока приостановлен.",
                                _ => "Остановка записана на этом устройстве. Ожидается ответ собеседника.",
                            };
                            let status = ui.small(message);
                            qualify_widget!(self, format!("recovery-refusal-status-{}", contact.slot), status);
                            let _ = &status;
                        }
                        if let Some(displayed) = &contact.refusal {
                            let refuse = ui.push_id((&contact.card, settings.generation, displayed), |ui| {
                                let text = if contact.refusal_state.as_deref() == Some("peer-refused") {
                                    "Подтвердить остановку"
                                } else { "Остановить смену" };
                                ui.add_enabled(self.recovery_discovery_action.is_none(), egui::Button::new(text))
                            }).inner;
                            qualify_widget!(self, format!("recovery-refuse-{}", contact.slot), refuse);
                            if refuse.clicked() && let Some(handle) = &self.handle {
                                match handle.recovery_refuse(contact.scope, settings.generation, displayed.clone()) {
                                    Ok(action) => self.recovery_discovery_action = Some(action),
                                    Err(error) => self.problem = Some(error.to_string()),
                                }
                            }
                        }
                        if contact.refusal_state.is_some() && (contact.refusal_state.as_deref() != Some("peer-committed")
                            || contact.final_review.is_none())
                        {
                            continue;
                        }
                        if contact.may_propose {
                            let start = ui.push_id((&contact.card, settings.generation, "restore-contact"), |ui| {
                                ui.add_enabled(self.recovery_discovery_action.is_none(), egui::Button::new("Восстановить связь"))
                            }).inner;
                            qualify_widget!(self, format!("recovery-propose-{}", contact.slot), start);
                            if start.clicked() && let Some(handle) = &self.handle {
                                match handle.recovery_propose(contact.scope, settings.generation) {
                                    Ok(action) => self.recovery_discovery_action = Some(action),
                                    Err(error) => self.problem = Some(error.to_string()),
                                }
                            }
                        } else if let Some(displayed) = &contact.final_review {
                            ui.small(if contact.renewing_final {
                                "Срок согласия истёк. Подтвердите ту же смену устройства снова."
                            } else {
                                "Новые сеансы подготовлены. Подтвердите смену для выбранной переписки."
                            });
                            let confirm = ui.push_id((&contact.card, settings.generation, displayed), |ui| {
                                let button = if contact.refusal_state.as_deref() == Some("peer-committed") {
                                    "Продолжить согласованную смену"
                                } else { "Подтвердить смену устройства" };
                                ui.add_enabled(self.recovery_discovery_action.is_none(), egui::Button::new(button))
                            }).inner;
                            qualify_widget!(self, format!("recovery-final-{}", contact.slot), confirm);
                            if confirm.clicked() && let Some(handle) = &self.handle {
                                match handle.recovery_final(contact.scope, settings.generation, displayed.clone()) {
                                    Ok(action) => self.recovery_discovery_action = Some(action),
                                    Err(error) => self.problem = Some(error.to_string()),
                                }
                            }
                        } else if let Some(displayed) = &contact.propose_review {
                            ui.small("Преемственность прежней связи подтверждена.");
                            let review = ui.push_id((&contact.card, settings.generation, displayed), |ui| {
                                let button = if contact.reviewed { "Подтвердить подготовку снова" } else { "Подготовить новые сеансы" };
                                ui.add_enabled(self.recovery_discovery_action.is_none(), egui::Button::new(button))
                            }).inner;
                            qualify_widget!(self, format!("recovery-review-{}", contact.slot), review);
                            if review.clicked() && let Some(handle) = &self.handle {
                                match handle.recovery_review(contact.scope, settings.generation, displayed.clone()) {
                                    Ok(action) => self.recovery_discovery_action = Some(action),
                                    Err(error) => self.problem = Some(error.to_string()),
                                }
                            }
                        } else if contact.reviewed {
                            ui.small(if contact.directions_ready {
                                "Оба устройства подтвердили подготовку новых сеансов."
                            } else {
                                "Подготовка подтверждена. Ожидается собеседник."
                            });
                        } else if contact.peer_proven {
                            ui.small(if contact.proposal_pending {
                                "Прежний собеседник найден. Ожидается согласование."
                            } else {
                                "Собеседник подтвердил преемственность нового устройства."
                            });
                        } else if contact.proposal_pending {
                            ui.small("Идёт поиск прежнего собеседника");
                        }
                    }
                }
                let package = ui.text_edit_singleline(&mut self.scope_recovery_package);
                qualify_widget!(self, "scope-recovery-package", package);
                ui.small("Полный путь к файлу комплекта");
                let witness = ui.text_edit_singleline(&mut self.scope_recovery_witness);
                qualify_widget!(self, "scope-recovery-witness", witness);
                ui.small("Полный путь к отдельному файлу подтверждения");
                if package.changed() || witness.changed() {
                    self.scope_recovery_receipt = None;
                    drop(self.scope_recovery_passphrase.take());
                }
                let pass = self.scope_recovery_passphrase.present(ui, "Пароль комплекта");
                qualify_widget!(self, "scope-recovery-passphrase", pass);
                let pending = self.scope_recovery_receipt.is_some_and(|(_, complete)| !complete)
                    || view.scoped_recovery.as_ref().is_some_and(|job| job.state == "pending");
                let package = PathBuf::from(&self.scope_recovery_package);
                let witness = PathBuf::from(&self.scope_recovery_witness);
                let enabled = self.handle.is_some() && !pending && package.is_absolute()
                    && witness.is_absolute() && package != witness && self.scope_recovery_passphrase.accepted_password();
                let (save, check) = ui.horizontal(|ui| {
                    let save = ui.add_enabled(enabled, egui::Button::new("Сохранить комплект"));
                    qualify_widget!(self, "scope-recovery-save", save);
                    let check = ui.add_enabled(enabled, egui::Button::new("Проверить комплект"));
                    qualify_widget!(self, "scope-recovery-verify", check);
                    (save.clicked(), check.clicked())
                }).inner;
                if (save || check) && let Some(handle) = &self.handle {
                    let operation = if save { ScopedRecoveryOperation::Export { package, witness } }
                        else { ScopedRecoveryOperation::Verify { package, witness } };
                    match handle.scoped_recovery(operation, self.scope_recovery_passphrase.take()) {
                        Ok(action) => self.scope_recovery_receipt = Some((action, false)),
                        Err(error) => {
                            self.scope_recovery_receipt = None;
                            self.problem = Some(error.to_string());
                        }
                    }
                }
                if self.scope_recovery_receipt.is_some_and(|(_, complete)| !complete) {
                    let notice = ui.label("Проверяю состояние операции…");
                    qualify_widget!(self, "scope-recovery-status", notice);
                } else if let Some(result) = view.scoped_recovery.as_ref()
                    .filter(|_| self.scope_recovery_receipt.is_some_and(|(_, complete)| complete))
                {
                    let message = match result.state.as_str() {
                        "pending" => "Проверяю комплект…",
                        "saved" => "Комплект и отдельное подтверждение сохранены",
                        "verified" => "Комплект совпадает с текущими идентичностями и подтверждением",
                        "verified_identifiers_only" => "Подтверждены идентичности. В старом комплекте нет списка прежних переписок.",
                        "historical" => "Идентичности или номер комплекта изменились. Сохраните и проверьте актуальный комплект.",
                        "currentness_unconfirmed" => "Актуальность комплекта не подтверждена. Проверьте комплект ещё раз.",
                        "failed" => "Комплект не прошёл проверку",
                        "package_saved_witness_unconfirmed" => "Файл комплекта сохранён. Проверьте файл подтверждения отдельно.",
                        _ => "Операция не подтверждена. Проверьте оба файла.",
                    };
                    let notice = ui.label(message);
                    qualify_widget!(self, "scope-recovery-status", notice);
                    if let Some(revision) = result.revision {
                        ui.small(format!("Номер комплекта {revision}"));
                    }
                    if let Some(problem) = &result.problem { ui.small(safe(problem)); }
                }
            });
            #[cfg(debug_assertions)]
            if self.qualification.is_some() {
                let viewport = ui.interact(_form.inner_rect, egui::Id::new("scope-recovery-viewport"), egui::Sense::hover());
                qualify_widget!(self, "scope-recovery-viewport", viewport);
            }
            let dismiss = ui.button("Закрыть");
            qualify_widget!(self, "scope-recovery-close", dismiss);
            close = dismiss.clicked();
        });
        self.scope_recovery_open = !close && !modal.should_close();
        if !self.scope_recovery_open {
            drop(self.scope_recovery_passphrase.take());
            self.account_restore.clear_words();
        }
    }

    fn prepare_recovery_contact(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        item: &kilogram_runtime_ipc::account3::RecoveryPreparationView,
    ) {
        use kilogram_runtime_ipc::account3::RecoveryPrepareAction as Prepare;
        let label = view.contacts.iter().find(|contact| contact.relationship == item.target.relationship)
            .map(|contact| safe(&contact.label)).unwrap_or_else(|| "Личная переписка".into());
        let action = ui.push_id((&item.target.relationship, &item.target.context, &item.permission, &item.displayed), |ui| {
            ui.label(label);
            if item.ready {
                ui.small("Подготовлено обеими сторонами");
                return None;
            }
            let enabled = self.recovery_discovery_action.is_none();
            if let Some(displayed) = &item.displayed {
                let approve = ui.add_enabled(enabled, egui::Button::new("Разрешить восстановление этой связи"));
                qualify_widget!(self, format!("recovery-prepare-approve-{}", item.target.relationship), approve);
                if approve.clicked() {
                    return Some(Prepare::Approve { displayed: displayed.clone() });
                }
            } else if item.permission.is_none() || item.expired || item.renew_after_replacement {
                let text = if item.renew_after_replacement {
                    "Подготовить снова после замены"
                } else if item.expired {
                    "Продлить подготовку"
                } else {
                    "Начать подготовку"
                };
                let allow = ui.add_enabled(enabled, egui::Button::new(text));
                qualify_widget!(self, format!("recovery-prepare-allow-{}", item.target.relationship), allow);
                if allow.clicked() {
                    return Some(Prepare::Allow { previous: item.permission.clone() });
                }
            } else if item.waiting {
                ui.small(if item.approved { "Ожидаем подтверждение собеседника" } else { "Ожидаем, когда собеседник начнёт подготовку" });
            }
            if item.can_cancel && let Some(permission) = &item.permission {
                let cancel = ui.add_enabled(enabled, egui::Button::new("Отменить подготовку"));
                qualify_widget!(self, format!("recovery-prepare-cancel-{}", item.target.relationship), cancel);
                if cancel.clicked() {
                    return Some(Prepare::Cancel { permission: permission.clone() });
                }
            }
            None
        }).inner;
        if let Some(action) = action && let Some(handle) = &self.handle {
            match handle.recovery_prepare(item.target.clone(), action) {
                Ok(action) => self.recovery_discovery_action = Some(action),
                Err(error) => self.problem = Some(error.to_string()),
            }
        }
    }

    fn scoped_invitation(&mut self, ctx: &egui::Context, view: &AccountView) {
        let mut open = self.scope_invite_open;
        if !open || self.closing { return; }
        let mut close = false;
        let mut action = None;
        egui::Window::new("Контекстное приглашение").id(egui::Id::new("scoped-contact-form"))
            .open(&mut open).collapsible(false).resizable(true).show(ctx, |ui| {
                ui.small("У этой переписки будет отдельный отпечаток. Ваш сетевой адрес может совпадать с другими переписками.");
                if let Some(problem) = &view.scoped_problem {
                    ui.colored_label(ui.visuals().warn_fg_color, safe(problem));
                }
                let enabled = self.handle.is_some() && view.scoped_problem.is_none();
                for record in &view.scoped_invites {
                    ui.push_id(&record.card, |ui| {
                        ui.label(safe(&record.label));
                        if record.expired {
                            ui.small("Срок приглашения истёк");
                            return;
                        }
                        if let Some(link) = view.scoped_link.as_ref().filter(|link| link.card == record.card && link.offer == record.offered) {
                            let copy = ui.add_enabled(enabled && record.can_copy, egui::Button::new("Скопировать приглашение"));
                            qualify_widget!(self, format!("scope-invite-copy:{}", record.card), copy);
                            if copy.clicked() {
                                #[cfg(debug_assertions)]
                                let private_channel = self.qualification.as_ref().is_some_and(|q| {
                                    q.copied(link.text.as_str()); true
                                });
                                #[cfg(not(debug_assertions))]
                                let private_channel = false;
                                invitation_clipboard(ui.ctx(), link.text.as_str(), private_channel);
                            }
                        }
                        if let Some(name) = &record.peer_name {
                            ui.label(format!("Имя собеседника · {}", safe(name)));
                        }
                        if let Some(peer) = &record.peer {
                            ui.small("Отпечаток собеседника");
                            ui.monospace(peer);
                        }
                        if let Some(own) = &record.own {
                            ui.small("Ваш отпечаток для этой переписки");
                            ui.monospace(own);
                        }
                        if record.waiting {
                            ui.small("Приглашение подтверждено здесь. Ожидается подтверждение собеседника.");
                        } else if let Some(shown) = &record.intent {
                            let confirm = ui.add_enabled(enabled, egui::Button::new("Подтвердить отпечатки"));
                            qualify_widget!(self, format!("scope-invite-confirm:{}", record.card), confirm);
                            if confirm.clicked() {
                                action = Some(ScopedInviteAction::Confirm { card: record.card.clone(), shown: shown.clone(), displayed_name: String::new() });
                            }
                        } else if record.peer_ready && !record.issuing {
                            let name_field = ui.add(egui::TextEdit::singleline(&mut self.scope_name).hint_text("Имя для собеседника, если нужно").char_limit(64));
                            qualify_widget!(self, "scope-invite-reply-name", name_field);
                            let reply = ui.add_enabled(enabled, egui::Button::new("Продолжить с этим отпечатком"));
                            qualify_widget!(self, format!("scope-invite-reply:{}", record.card), reply);
                            if reply.clicked() {
                                action = Some(ScopedInviteAction::Confirm { card: record.card.clone(), shown: record.offered.clone(), displayed_name: self.scope_name.clone() });
                            }
                        } else {
                            ui.small("Ожидается ответ собеседника");
                        }
                    });
                    ui.separator();
                }
                if view.contacts.len() < 4 && view.scoped_invites.iter().all(|record| record.expired) {
                    let alias = ui.add(egui::TextEdit::singleline(&mut self.scope_alias).hint_text("Локальное имя контакта").char_limit(64));
                    qualify_widget!(self, "scope-local-label", alias);
                    let name = ui.add(egui::TextEdit::singleline(&mut self.scope_name).hint_text("Имя для собеседника, если нужно").char_limit(64));
                    qualify_widget!(self, "scope-invite-name", name);
                    let link = ui.add(egui::TextEdit::singleline(&mut *self.scope_invitation).hint_text("Полученная ссылка").char_limit(16 * 1024));
                    qualify_widget!(self, "scope-invite-value", link);
                    let allowed = enabled && !self.scope_alias.trim().is_empty();
                    let created = ui.add_enabled(allowed && self.scope_invitation.is_empty(), egui::Button::new("Создать приглашение"));
                    qualify_widget!(self, "scope-invite-create", created);
                    let joined = ui.add_enabled(allowed && !self.scope_invitation.is_empty(), egui::Button::new("Проверить приглашение"));
                    qualify_widget!(self, "scope-invite-join", joined);
                    if created.clicked() || joined.clicked() {
                        action = Some(ScopedInviteAction::Start { alias: self.scope_alias.clone(), displayed_name: self.scope_name.clone(),
                            invitation: joined.clicked().then(|| self.scope_invitation.clone()) });
                    }
                }
                let hide = ui.button("Закрыть");
                qualify_widget!(self, "scope-invite-close", hide);
                close = hide.clicked();
            });
        if let Some(command) = action && let Some(handle) = &self.handle {
            match handle.scoped_invite(command) {
                Ok(_) => { self.scope_invitation.zeroize(); self.scope_alias.clear(); }
                Err(error) => self.problem = Some(error.to_string()),
            }
        }
        self.scope_invite_open = open && !close;
        if !self.scope_invite_open { self.scope_invitation.zeroize(); }
    }
    fn chat(&mut self, ctx: &egui::Context, view: &AccountView) {
        egui::CentralPanel::default().show(ctx,|ui|{
            self.dormant_drafts(ui, view);
            if let Some(snapshot)=&view.composers {
                if !snapshot.available&&!snapshot.loading{ui.colored_label(ui.visuals().warn_fg_color,"Черновики недоступны; история не удалена. Новые отправки не создаются.");}
                if let Some(problem)=&snapshot.problem{if !snapshot.loading{ui.small(safe(problem));}}
                if !snapshot.loading && (!snapshot.available || snapshot.problem.is_some()) {
                    let check=ui.add_enabled(self.draft_action.is_none(),egui::Button::new("Проверить сохранение"));
                    qualify_widget!(self,"draft-check",check);
                    if check.clicked(){self.check_draft_storage();}
                }
            }
            let conversation=self.active.as_ref().and_then(|key|view.contacts.iter().flat_map(|c|c.conversations.iter().map(move|v|(c,v))).find(|(_,v)|v.choice.key()==*key));
            let Some((contact,conversation))=conversation else{
                let pending = view.focused_contact.as_ref().and_then(|id| view.contacts.iter().find(|c| &c.relationship == id))
                    .or_else(|| if view.contacts.len() == 1 { view.contacts.first().filter(|c| c.conversations.is_empty()) } else { None });
                if let Some(contact) = pending {
                    ui.heading(format!("Добавление: {}", safe(&contact.label)));
                    let status = ui.label(contact.setup_label(view.network_waiting));
                    qualify_widget!(self, "setup-status", status);
                    ui.small("Пока переписка готовится, текст ниже остаётся без адресата.");
                } else {
                    ui.heading(if view.contacts.is_empty(){"Добро пожаловать в Kilogram"}else{"Выберите переписку"});
                    ui.label("История хранится на ваших устройствах. Добавьте собеседника одним приглашением.");
                }
                workspace::composer(ui, "unbound", |ui| {
                    ui.separator();ui.label("Черновик без адресата. Он не будет отправлен автоматически.");
                    let enabled=!self.closing&&!self.close_prompt&&self.draft_action.is_none()&&!view.composers.as_ref().is_some_and(|s|s.loading);
                    let response=ui.add_enabled_ui(enabled,|ui|self.unbound.edit(ui,egui::Id::new("unbound-draft"))).inner;
                    self.last_editor=Some(kilogram_first_dialog::composer::UNBOUND.into());
                    qualify_widget!(self,"unbound-composer",response);
                    let status=ui.small(self.unbound.status());qualify_widget!(self,"draft-status",status);
                    let (save,discard)=ui.horizontal(|ui|{let a=ui.add_enabled(enabled&&self.unbound.reference.is_some(),egui::Button::new("Сохранить сейчас"));qualify_widget!(self,"draft-save",a);let b=ui.add_enabled(enabled&&!self.unbound.is_empty()&&self.unbound.reference.is_some(),egui::Button::new("Удалить черновик"));qualify_widget!(self,"draft-discard",b);(a.clicked(),b.clicked())}).inner;
                    if save{self.save_current_draft(None);}if discard{self.discard_current_draft(None);}
                });
                return;
            };
            let key=conversation.choice.key();
            if self.archive_panel(ui, &conversation.choice) {
                self.last_editor = None;
                return;
            }
            let file_target = self.gesture_target.as_ref().filter(|target| target.key() == key).cloned();
            let file_view = self.handle.as_ref().zip(file_target.as_ref()).and_then(|(handle, target)| handle.file_status(target));
            if self.file_export.as_ref().is_some_and(|export| file_target.as_ref().is_none_or(|target| !export.matches(target))) {
                self.file_export = None;
            }
            let context=conversation.choice.draft_binding();
            let draft_binding_matches=!self.drafts.get(&key).is_some_and(|d|d.context.as_ref().is_some_and(|old|*old!=context)||d.reference.as_ref().is_some_and(|r|!r.matches_choice(&conversation.choice)));
            let kind = if conversation.previous {
                "Прежняя личная переписка"
            } else if conversation.scoped {
                "Контекстная переписка"
            } else {
                "Личная переписка"
            };
            let (setup, details_button, search_button, files_button) = workspace::header(
                ui, &safe(&contact.label), kind,
                contact.conversation_label(conversation, view.network_waiting), self.details_open,
            );
            qualify_widget!(self, "setup-status", setup);
            qualify_widget!(self, "conversation-details", details_button);
            if details_button.clicked() {
                self.details_open = !self.details_open;
            }
            self.search_header(ui, search_button);
            self.conversation_files_header(ui, files_button);
            let mut details = self.details_open;
            let mut archive_opened = false;
            let close_details = workspace::details(ui.ctx(), &safe(&contact.label), &mut details, |ui| {
                ui.small("История доступна локально. Доставка на устройство не означает прочтение.");
                if conversation.scoped {
                    archive_opened = self.archive_button(ui, &conversation.choice);
                    let identity = ui.add(egui::Label::new(format!("Отпечаток {}", context.peer_account)).wrap());
                    qualify_widget!(self, "scoped-fingerprint", identity);
                    if contact.conversations.first().is_some_and(|first| first.choice.key() == key) {
                        self.disclosure_panel(ui, view, file_target.as_ref());
                        self.scoped_advance(ui, view, contact, file_target.as_ref());
                    }
                } else if conversation.previous {
                    ui.small("История и ранее отправленные сообщения");
                } else if view.scoped_available && contact.active && contact.approved
                    && contact.conversations.first().is_some_and(|first| first.choice.key() == key)
                {
                    self.scoped_upgrade(ui, view, contact, file_target.as_ref());
                }
            });
            if let Some(close) = close_details {
                qualify_widget!(self, "conversation-details-close", close);
            }
            self.details_open = details && !archive_opened;
            if archive_opened {
                self.last_editor = None;
                return;
            }
            if let Some(issue)=&view.network_issue{ui.colored_label(ui.visuals().warn_fg_color,safe(issue));}
            if conversation.waiting_revisions > 0 { ui.small(format!("Редакции ожидают исходную версию · {}", conversation.waiting_revisions)); }
            if conversation.unavailable_revisions > 0 { ui.small(format!("Редакции сохранены отдельно. Исходная версия недоступна · {}", conversation.unavailable_revisions)); }
            if conversation.installed && !conversation.permission_is_current() && !conversation.scoped {
                ui.horizontal(|ui|{ui.label("Разрешение на отправку сейчас недоступно");let renew=ui.push_id(("renew",&key,self.gesture_target.as_ref().map(PresentedTarget::generation)),|ui|ui.button("Посмотреть новые условия")).inner;qualify_widget!(self,"renew",renew);if renew.clicked(){if let(Some(handle),Some(target))=(&self.handle,&self.gesture_target){match handle.renew(target){Ok(_)=>{self.decision_open=true;self.decision=None;self.gesture_decision=None;},Err(e)=>self.problem=Some(e.to_string())}}}});
            }
            if self.conversation_files_panel(ui) {
                return;
            }
            if self.direct_reply_overlay(ui, view, file_target.as_ref(), file_view.as_ref(), &contact.label) {
                self.last_editor = None;
                return;
            }
            let reply_actions = self.reply_actions_allowed();
            workspace::composer(ui, &key, |ui| {
                if !draft_binding_matches{ui.colored_label(ui.visuals().warn_fg_color,"Есть черновик прежнего контекста. Он сохранён отдельно и не будет показан или отправлен этому собеседнику.");return;}
                if !self.unbound.is_empty(){
                    ui.horizontal(|ui|{ui.label("Есть текст без адресата");let transfer=ui.push_id(("transfer-unbound",&key,self.unbound.revision,self.gesture_target.as_ref().map(PresentedTarget::generation)),|ui|ui.add_enabled(!self.close_prompt&&!self.closing&&self.draft_action.is_none()&&self.gesture_target.as_ref().is_some_and(|t|t.key()==key),egui::Button::new("Вставить этот черновик сюда"))).inner;qualify_widget!(self,"draft-transfer",transfer);if transfer.clicked(){self.start_transfer(&key);}});
                }
                let target_ready=self.gesture_target.as_ref().is_some_and(|t|t.key()==key) && !self.input_consumed && !self.closing && !self.close_prompt && !self.add_open && !self.help_open && self.problem.is_none() && !(self.decision_open && view.decision.is_some());
                let ready=conversation.installed && conversation.queue_ready && conversation.permission_is_current() && !view.network_waiting && !self.ime.waiting() && target_ready && self.draft_action.is_none() && self.pending.get(&key).is_none_or(|s|!s.blocks_new_message());
                if conversation.installed && conversation.permission_is_current() && !conversation.queue_ready {ui.small("Готовлю переписку к первой отправке. Текст остаётся в черновике.");}
                let context_capacity = view.composers.as_ref().map_or(8, |snapshot| snapshot.context_capacity);
                if !self.drafts.contains_key(&key) && self.drafts.len() >= context_capacity {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("Достигнут предел черновиков переписок: {context_capacity}."));
                    return;
                }
                let draft=self.drafts.entry(key.clone()).or_default();
                draft.context=Some(context);
                draft.persistence_expected=view.composers.is_some();
                let editor_enabled=!self.closing&&!self.close_prompt&&self.draft_action.is_none()&&!view.composers.as_ref().is_some_and(|s|s.loading);
                if let Some(target) = draft.reply {
                    let cancel = self.replies.composer(ui, target, editor_enabled);
                    qualify_widget!(self, "reply-cancel", cancel);
                    if cancel.clicked() { draft.set_reply(None); }
                    if draft.text.len() > kilogram_protocol::replies_v1::MAX_TEXT {
                        ui.small("Текст с ответом превышает 3840 байт. Сократите его или уберите ссылку.");
                    }
                }
                let response=ui.add_enabled_ui(editor_enabled,|ui|draft.edit(ui,editor_id(&key))).inner;self.last_editor=Some(key.clone());
                focus_composer(&mut self.composer_focus,&key,self.navigation_epoch,target_ready,&response);
                qualify_widget!(self,"composer",response);
                if draft.rejected{ui.colored_label(ui.visuals().warn_fg_color,"Предел4096 байт; предыдущий черновик сохранён");}
                if self.ime.matches(Some(&key),self.navigation_epoch) && !self.ime.preedit.is_empty(){ui.small(self.ime.preedit.as_str());}
                let status=ui.small(draft.status());qualify_widget!(self,"draft-status",status);
                let send_ready=composer_can_send(ready&&(!draft.persistence_expected||draft.reference.is_some()),draft);
                let enter=send_ready && response.has_focus() && !self.ime.waiting() && self.send_key;
                self.send_key=false;
                let revision = draft.revision;
                let saved = draft.reference.is_some();
                let can_discard = saved && draft.has_value();
                let (clicked, save, discard) = ui.horizontal_wrapped(|ui| {
                    let send = send_button(ui, send_ready, &key,
                        self.gesture_target.as_ref().map_or(0, PresentedTarget::generation), revision);
                    qualify_widget!(self, "send", send);
                    self.attachment_button(ui, file_target.as_ref(), file_view.as_ref(), target_ready && !self.input_consumed);
                    let actions = ui.menu_button("Черновик", |ui| {
                        let save = ui.add_enabled(editor_enabled && saved, egui::Button::new("Сохранить сейчас"));
                        qualify_widget!(self, "draft-save", save);
                        let discard = ui.add_enabled(editor_enabled && can_discard, egui::Button::new("Удалить черновик"));
                        qualify_widget!(self, "draft-discard", discard);
                        if save.clicked() || discard.clicked() {
                            ui.close();
                        }
                        (save.clicked(), discard.clicked())
                    });
                    qualify_widget!(self, "composer-draft-menu", actions.response);
                    let (save, discard) = actions.inner.unwrap_or_default();
                    (send.clicked(), save, discard)
                }).inner;
                if save{self.save_current_draft(Some(&key));}if discard{self.discard_current_draft(Some(&key));}
                if enter || clicked{self.send();}
            });
            if let Some(current)=self.pending.get(&key).cloned(){
                let reference=current.reference();let state=current.state().clone();
                ui.label(match state{SendState::Checking=>"Сохраняю…",SendState::Queued=>"В очереди на этом устройстве",SendState::Materialized=>"В локальной истории; доставка не подтверждена",SendState::Delivered=>"На устройстве собеседника",SendState::Refused=>"Не принято в очередь; текст остаётся в черновике",SendState::NotFound=>"Исходный запрос не найден в локальной очереди",SendState::Blocked=>"Отправка заблокирована; проверьте исходную операцию",_=>"Проверяю исходную отправку"});
                if current.draft_clear_pending(){ui.small("Очередь подтверждена; сохранение состояния черновика не подтверждено.");}
                ui.horizontal_wrapped(|ui|{
                    if current.draft_clear_pending() || matches!(state, SendState::Unconfirmed | SendState::RetryAvailable | SendState::NotFound | SendState::Materialized) {
                        let label = if state == SendState::Materialized { "Проверить доставку" } else { "Проверить отправку" };
                        let inspect = ui.push_id((&key, reference.request_id()), |ui| ui.button(label)).inner;
                        qualify_widget!(self, "send-inspect", inspect);
                        if inspect.clicked() && let Some(handle) = &self.handle {
                            if let Err(error) = handle.inspect_send(&reference, false) {
                                self.problem = Some(error.to_string());
                            }
                        }
                    }
                    if matches!(state,SendState::RetryAvailable|SendState::NotFound) {let retry=ui.button("Повторить исходную операцию");qualify_widget!(self,"send-resume",retry);if retry.clicked(){if let Some(handle)=&self.handle{if let Err(e)=handle.inspect_send(&reference,true){self.problem=Some(e.to_string());}}}}
                });
            }
            if let (Some(target), Some(status)) = (file_target.as_ref(), file_view.as_ref())
                && (status.action.is_some() || !status.exports.is_empty()
                    || status.records.iter().any(|card| card.event.is_none()))
            {
                workspace::auxiliary(ui, ("direct-file-activity", &key), |ui| {
                    let enabled = target.key() == key && !self.input_consumed && !self.closing
                        && !self.close_prompt && !self.add_open && !self.help_open
                        && self.problem.is_none() && !(self.decision_open && view.decision.is_some())
                        && self.draft_action.is_none();
                    self.file_activity(ui, target, status, enabled);
                });
            }
            self.reading_controls(ui);
            self.search_panel(ui);
            let revision_target = file_target.clone().map(RevisionSelection::Direct);
            if self.search.results_shown() {
                if let Some(target) = revision_target {
                    self.revision_editor(ui.ctx(), view, &target, None);
                }
                return;
            }
            let preview = match self.search.daily_page() {
                Some(kilogram_cli::peer_app::ReadingPage::Direct { rows, .. }) =>
                    Some(rows.iter().cloned().collect::<VecDeque<_>>()),
                _ => None,
            };
            let image_surface = self.image_surface();
            let image_enabled = self.image_can_open();
            let history=self.history.entry(key.clone()).or_default();
            if conversation.history_ready && !history.loaded && !history.loading && history.problem.is_none() {
                if let Some(handle)=&self.handle {match handle.history(&conversation.choice,None){Ok(())=>history.loading=true,Err(e)=>history.problem=Some(e.to_string())}}
            }
            if conversation.installed && !conversation.history_ready && !history.loaded && history.problem.is_none() {ui.label("Подготавливаю локальную историю…");}
            if preview.is_none() {
            if history.loading{ui.label("Загружаю проверенную историю…");}
            if let Some(problem)=&history.problem{
                ui.colored_label(ui.visuals().warn_fg_color,"История ещё не подтверждена. Сообщения и прежняя позиция сохранены.");
                ui.collapsing("Подробности проверки истории",|ui|{ui.label(safe(problem));});
                let retry=history_button(ui,"Проверить историю заново",&key,"first",None,!history.loading && !self.reading.busy());qualify_widget!(self,"history-first",retry);
                if retry.clicked() && let Some(handle)=&self.handle {
                    match handle.history(&conversation.choice,None){Ok(())=>{self.reading.normal_history();history.loading=true;history.reset_on_page=true;history.problem=None;},Err(e)=>history.problem=Some(e.to_string())}
                }
            }
            else if history.loaded {
                let first=history_button(ui,"К началу истории",&key,"first",None,!history.loading && !self.reading.busy());qualify_widget!(self,"history-first",first);
                if first.clicked() && let Some(handle)=&self.handle{match handle.history(&conversation.choice,None){Ok(())=>{self.reading.normal_history();history.loading=true;history.reset_on_page=true;},Err(e)=>history.problem=Some(e.to_string())}}
            }
            if history.continuation.is_some(){let next=history_button(ui,"Следующая страница истории",&key,"next",history.last_query,!history.loading && !self.reading.busy());qualify_widget!(self,"history-next",next);if next.clicked(){if let Some(handle)=&self.handle{match handle.history(&conversation.choice,history.continuation.as_ref()){Ok(())=>{self.reading.normal_history();history.loading=true;},Err(e)=>history.problem=Some(e.to_string())}}}}
            if self.reading.direct.is_some() {
                let latest = ui.add_enabled(!self.reading.busy(), egui::Button::new("К последним").small());
                qualify_widget!(self, "history-return-latest", latest);
                if latest.clicked() { self.reading.normal_history(); }
            }
            }
            let mut revision_row = None;
            let mut revision_offer = None;
            let verified_end = history.loaded && history.continuation.is_none();
            self.reading.resume_verified_direct_end(&history.rows);
            let parked = self.reading.direct.clone();
            let displayed = preview.as_ref().or(parked.as_deref()).unwrap_or(&history.rows);
            let search_serial = self.search.preview().map(|preview| preview.serial);
            let reaction_surface = reactions::surface(self.navigation_epoch, search_serial, None);
            let scroll_id = search_serial.map_or_else(|| key.clone(), |serial| format!("search-{key}-{serial}"));
            let out = history_scroller(&scroll_id,ui.available_height(), preview.is_none() && self.reading.stick_to_end(verified_end)).show(ui,|ui|{
                for row in displayed {
                    workspace::bubble(ui, !row.incoming, |ui| {
                        if row.reply {
                            self.replies.chip(ui, &row.event_id, self.handle.as_ref(), &self.reading, reply_actions,
                                #[cfg(debug_assertions)] &mut self.qualification);
                        }
                        if let Some(file)=&row.attachment {
                            files::DirectFileRow {
                                handle: self.handle.as_ref(),
                                target: file_target.as_ref(),
                                status: file_view.as_ref(),
                                search: &self.search,
                                reading: &mut self.reading,
                                picker: &mut self.file_picker,
                                problem: &mut self.problem,
                                image: image_enabled.then_some((&mut self.image_viewer, self.frame, image_surface)),
                                #[cfg(debug_assertions)]
                                qualification: &mut self.qualification,
                            }.show(ui, row, file, true, false);
                            if revision_target.is_some() && let Some(action) = revisions::row_actions(
                                ui, egui::Id::new((&key, self.navigation_epoch,
                                    file_target.as_ref().map(PresentedTarget::generation))),
                                &row.event_id, "", None, None,
                                replies::version(&row.event_id, true, None, reply_actions),
                                forwarding::direct_file_selection(file_view.as_ref(), &row.event_id),
                                #[cfg(debug_assertions)] &mut self.qualification,
                            ) { revision_row = Some(action); }
                            reactions::show(ui, self.handle.as_ref(), &self.reading, &mut self.reactions, reaction_surface, &row.event_id,
                                replies::version(&row.event_id, true, None, true), reply_actions,
                                #[cfg(debug_assertions)] &mut self.qualification);
                            return;
                        }
                        let text = revisions::visible_text(row.text.as_str(), row.version.as_ref());
                        if revision_offer.is_none() {
                            revision_offer = self.revisions.shown_offer(&row.event_id, row.edit.as_ref(), text);
                        }
                        let response=history_message(ui,text);
                        let response=self.search.highlight(ui, response, row.reading_point);
                        self.reading.visible(ui, &response, row.reading_point);
                        let _=&response;
                        #[cfg(debug_assertions)]
                        if let Some(q)=&mut self.qualification{q.message_text(ui,text,&row.event_id,&response);}
                        if revision_target.is_some() && let Some(action) = revisions::row_actions(
                            ui, egui::Id::new((&key, self.navigation_epoch,
                                file_target.as_ref().map(PresentedTarget::generation))),
                            &row.event_id, text, row.version.as_ref(), row.edit.as_ref(),
                            replies::version(&row.event_id, false, row.version.as_ref(), reply_actions),
                            forwarding::text_selection(row.version.as_ref()),
                            #[cfg(debug_assertions)] &mut self.qualification,
                        ) { revision_row = Some(action); }
                        // The asynchronous reaction summary must not move this row's action popup.
                        reactions::show(ui, self.handle.as_ref(), &self.reading, &mut self.reactions, reaction_surface, &row.event_id,
                            replies::version(&row.event_id, false, row.version.as_ref(), true), reply_actions,
                            #[cfg(debug_assertions)] &mut self.qualification);
                    });
                }
                if preview.is_none() {
                for pending in view.pending.iter().filter(|p|p.reference.context_key()==key && !history.rows.iter().any(|r|r.request_id==p.reference.request_id())) {
                    workspace::bubble(ui,true,|ui|{history_message(ui,pending.text.as_str());ui.small("Сохранено на этом устройстве; проверяю доставку");});
                }
                if let Some(current)=self.pending.get(&key)
                    && current.blocks_new_message()
                    && !view.pending.iter().any(|p|p.reference.same_request(current.reference()))
                    && !history.rows.iter().any(|r|r.request_id==current.reference().request_id()) {
                    workspace::bubble(ui,true,|ui|{
                        history_message(ui,current.reference().original_text());
                        ui.small("Исходный текст сохранён в этом окне; результат отправки ещё проверяется");
                    });
                }
                }
            });
            if preview.is_none() {
                self.reading.direct_scroll(&out, verified_end, displayed);
            }
            if let Some(target) = revision_target {
                if let Some(action) = revision_row {
                    self.revision_row(&target, action, &format!("Личная переписка · {}", contact.label),
                        &format!("Получатель · {}", contact.label));
                }
                self.revision_editor(ui.ctx(), view, &target, revision_offer.as_ref());
            }
        });
    }

    fn scoped_advance(&mut self, ui: &mut egui::Ui, view: &AccountView, contact: &ContactView, target: Option<&PresentedTarget>) {
        let current = view.scoped_advance.as_ref().filter(|record| record.relationship == contact.relationship
            && target.is_some_and(|target| target.key() == record.context));
        let panel = ui.collapsing("Устройство и разрешение", |ui| {
            let enabled = target.is_some() && self.handle.is_some() && !self.closing && !self.close_prompt;
            if let Some(record) = current {
                let renewal = record.renew_permission;
                let status = match record.status {
                    "complete" if renewal => "Новое разрешение сохранено. Идёт подключение.",
                    "confirm" if renewal => "Сверьте отпечаток текущего устройства и подтвердите новое разрешение.",
                    "complete" => "Устройство обновлено. Идёт подключение новой сессии.",
                    "renew-after-advance" => "Смена устройства завершена. Для отправки нужно новое разрешение.",
                    "reconciling" => "Завершаю ранее подтверждённую смену устройства. История доступна.",
                    "waiting-routes" => "Смена устройства сохранена. Ожидаю обновления маршрута собеседника.",
                    "expired" => "Срок подтверждения истёк. Прежняя история доступна.",
                    "staged" => "Ожидаю подтверждение готовности от собеседника.",
                    "preparing" => "Обе стороны готовят новую сессию.",
                    "confirm" => "Сверьте отпечатки перед подтверждением.",
                    _ => "Ожидаю ответ собеседника.",
                };
                let status = ui.label(status);
                qualify_widget!(self, "scope-device-status", status);
                if let Some(former) = &record.former {
                    ui.small(if renewal { "Текущее устройство" } else { "Прежнее устройство" });
                    ui.monospace(former);
                }
                if !renewal && let Some(successor) = &record.successor {
                    ui.small("Новое устройство");
                    ui.monospace(successor);
                }
                if let Some(link) = &record.link {
                    let copy = ui.add_enabled(enabled, egui::Button::new(if renewal {
                        "Скопировать ссылку для нового разрешения"
                    } else { "Скопировать ссылку смены устройства" }));
                    qualify_widget!(self, "scope-device-copy", copy);
                    if copy.clicked() {
                        #[cfg(debug_assertions)]
                        let private_channel = self.qualification.as_ref().is_some_and(|q| { q.copied(link.as_str()); true });
                        #[cfg(not(debug_assertions))]
                        let private_channel = false;
                        invitation_clipboard(ui.ctx(), link.as_str(), private_channel);
                    }
                }
                if let Some(shown) = &record.confirmation {
                    ui.small("Новое разрешение действует семь дней с создания предложения.");
                    let approve = ui.add_enabled(enabled, egui::Button::new(if renewal {
                        "Подтвердить новое разрешение"
                    } else { "Подтвердить новое устройство" }));
                    qualify_widget!(self, "scope-device-confirm", approve);
                    if approve.clicked() {
                        return Some(ScopedAdvanceAction::Confirm { shown: shown.clone() });
                    }
                }
            }
            if current.is_some_and(|record| !record.can_start) { return None; }
            if self.scope_device_invitation.trim().is_empty() {
                let renew = ui.add_enabled(enabled, egui::Button::new("Запросить новое разрешение"));
                qualify_widget!(self, "scope-device-renew", renew);
                if renew.clicked() {
                    return Some(ScopedAdvanceAction::RenewPermission);
                }
            }
            ui.small("Прежняя история сохраняется. Смена устройства требует согласия собеседника.");
            let invitation = ui.add_enabled(enabled,
                egui::TextEdit::singleline(&mut *self.scope_device_invitation).id_salt(("scope-device-invitation", &contact.relationship))
                    .hint_text("Ссылка от собеседника"));
            qualify_widget!(self, "scope-device-invitation", invitation);
            let provided = !self.scope_device_invitation.trim().is_empty();
            let button = ui.add_enabled(enabled, egui::Button::new(if provided { "Проверить ссылку" } else { "Сменить устройство" }));
            qualify_widget!(self, "scope-device-start", button);
            button.clicked().then(|| ScopedAdvanceAction::Start { invitation: provided.then(|| self.scope_device_invitation.clone()) })
        });
        qualify_widget!(self, "scope-device-panel", panel.header_response);
        if let Some(action) = panel.body_returned.flatten()
            && let (Some(handle), Some(target)) = (&self.handle, target)
        {
            match handle.scoped_advance(target, action) {
                Ok(_) => self.scope_device_invitation.clear(),
                Err(error) => self.problem = Some(error.to_string()),
            }
        }
    }

    fn scoped_upgrade(&mut self, ui: &mut egui::Ui, view: &AccountView, contact: &ContactView, target: Option<&PresentedTarget>) {
        let current = view.scoped_upgrades.iter().find(|v| v.card == contact.relationship);
        let panel = ui.collapsing("Перейти на контекстную идентичность", |ui| {
            ui.small("Обе стороны подтверждают новые отпечатки. Прежняя переписка и файлы останутся на карточке контакта.");
            ui.small("Сеть по-прежнему может связать переписки по общему адресу и времени соединения.");
            let enabled = target.is_some() && self.handle.is_some() && !self.closing && !self.close_prompt;
            let mut action = None;
            if let Some(record) = current {
                if record.expired {
                    ui.label("Срок предложения истёк");
                } else if record.reply_needed {
                    ui.label("Собеседник предложил перейти на контекстную идентичность.");
                } else if record.displayed.is_none() {
                    ui.label("Ожидается ответ собеседника");
                }
                if let Some(name) = &record.peer_name {
                    ui.label(format!("Имя в новой переписке · {}", safe(name)));
                }
                if let (Some(own), Some(peer)) = (&record.own, &record.peer) {
                    egui::Grid::new("upgrade-fingerprints").show(ui, |ui| {
                        ui.label("Ваш прежний отпечаток"); ui.monospace(&record.old_own); ui.end_row();
                        ui.label("Прежний отпечаток собеседника"); ui.monospace(&record.old_peer); ui.end_row();
                        ui.label("Ваш новый отпечаток"); ui.monospace(own); ui.end_row();
                        ui.label("Новый отпечаток собеседника"); ui.monospace(peer); ui.end_row();
                    });
                    if let Some(shown) = &record.displayed && !record.waiting {
                        let button = ui.add_enabled(enabled, egui::Button::new("Подтвердить отпечатки"));
                        qualify_widget!(self, "scope-confirm", button);
                        if button.clicked() { action = Some(ScopedUpgradeAction::Confirm { shown: shown.clone() }); }
                    }
                }
                if record.waiting {
                    ui.small("Отпечатки подтверждены на этом устройстве");
                }
                if record.may_seal {
                    ui.small("Новые сообщения появятся в отдельной переписке после подтверждения перехода обеими сторонами.");
                    let button = ui.add_enabled(enabled, egui::Button::new("Подтвердить переход"));
                    qualify_widget!(self, "scope-seal", button);
                    if button.clicked() { action = Some(ScopedUpgradeAction::Seal { shown: record.offer.clone() }); }
                }
                if record.may_decline {
                    let button = ui.add_enabled(enabled, egui::Button::new("Отказаться от перехода"));
                    qualify_widget!(self, "scope-decline", button);
                    if button.clicked() { action = Some(ScopedUpgradeAction::Decline { shown: record.offer.clone() }); }
                }
            }
            if current.is_none_or(|record| record.expired || record.reply_needed) {
                let id = ui.make_persistent_id(("scoped-display-name", &contact.relationship));
                let mut name = ui.data_mut(|data| data.get_temp::<String>(id).unwrap_or_default());
                let name_field = ui.add_enabled(enabled, egui::TextEdit::singleline(&mut name)
                    .hint_text("Имя для собеседника, если нужно").char_limit(64));
                qualify_widget!(self, "scope-name", name_field);
                ui.data_mut(|data| data.insert_temp(id, name.clone()));
                let response = ui.add_enabled(enabled, egui::Button::new(if current.is_some_and(|v| v.reply_needed && !v.expired) {
                    "Продолжить с этим собеседником"
                } else {
                    "Предложить переход"
                }));
                qualify_widget!(self, "scope-propose", response);
                if response.clicked() {
                    action = Some(if let Some(pending) = current.filter(|v| v.reply_needed && !v.expired) {
                        ScopedUpgradeAction::Reply { shown: pending.offer.clone(), name }
                    } else {
                        ScopedUpgradeAction::Start { name }
                    });
                }
            }
            if let (Some(command), Some(target), Some(session)) = (action, target, self.handle.as_ref()) {
                if let Err(error) = session.scoped_upgrade(target, command) {
                    self.problem = Some(error.to_string());
                }
            }
        });
        qualify_widget!(self, "scope-transition", panel.header_response);
    }
    fn add_panel(&mut self, ctx: &egui::Context) {
        if !self.add_open {
            return;
        }
        let mut open = self.add_open;
        egui::Window::new("Добавить собеседника")
            .id(egui::Id::new("add-contact"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label("Имя хранится только у вас и не подтверждает личность.");
                let label = ui.add(
                    egui::TextEdit::singleline(&mut self.add_label)
                        .id(egui::Id::new("contact-label"))
                        .char_limit(64)
                        .hint_text("Имя собеседника"),
                );
                qualify_widget!(self, "add-label", label);
                ui.label("Если собеседник уже прислал приглашение, вставьте его сюда:");
                let previous = self.add_invite.clone();
                let invite = ui.add(
                    egui::TextEdit::singleline(&mut *self.add_invite)
                        .id(egui::Id::new("invitation-input"))
                        .password(true)
                        .char_limit(16383)
                        .hint_text("Одно приглашение"),
                );
                qualify_widget!(self, "add-invitation", invite);
                if self.add_invite.len() >= 16 * 1024 {
                    self.add_invite = previous;
                    self.problem = Some("Приглашение слишком длинное".into());
                }
                ui.horizontal(|ui| {
                    let join_button = ui.button("Добавить по приглашению");
                    let invite_button = ui.button("Создать приглашение");
                    qualify_widget!(self, "add-join", join_button);
                    qualify_widget!(self, "add-create", invite_button);
                    let join = join_button.clicked();
                    let invite = invite_button.clicked();
                    if join || invite {
                        if join && self.add_invite.is_empty() {
                            self.problem = Some("Вставьте приглашение собеседника".into());
                            return;
                        }
                        if let Some(handle) = &self.handle {
                            let label =
                                (!self.add_label.is_empty()).then(|| self.add_label.clone());
                            match handle.add(label, join.then(|| self.add_invite.clone())) {
                                Ok(_) => {
                                    self.add_open = false;
                                    self.add_invite.zeroize();
                                    self.add_label.clear();
                                    self.decision_open = true;
                                }
                                Err(e) => self.problem = Some(e.to_string()),
                            }
                        }
                    }
                });
            });
        self.add_open &= open;
    }
    fn decision_panel(&mut self, ctx: &egui::Context, view: &AccountView) {
        let Some(card) = &view.decision else { return };
        if !self.decision_open {
            return;
        }
        let shown = self
            .gesture_decision
            .as_ref()
            .filter(|d| d.generation() == card.offer.generation())
            .cloned();
        let mut open = true;
        egui::Window::new(if card.renewal {
            "Новые условия переписки"
        } else {
            if card.kind == DecisionKind::Migration {
                "Открытие прежнего аккаунта"
            } else {
                "Решение о собеседнике"
            }
        })
        .id(egui::Id::new(("decision-card", card.offer.generation())))
        .open(&mut open)
        .collapsible(false)
        .show(ctx, |ui| {
            ui.label(safe(&card.text));
            ui.small("Имя не подтверждает личность. Сверьте аккаунт по известному вам каналу.");
            let (action, responses) = decision_buttons(
                ui,
                card.offer.generation(),
                shown.as_ref().map(PresentedDecision::generation),
                self.input_consumed || self.closing,
                card.kind == DecisionKind::Migration,
            );
            qualify_widget!(self, "decision-accept", responses[0]);
            qualify_widget!(self, "decision-decline", responses[1]);
            if let Some(action) = action
                && let (Some(handle), Some(shown)) = (&self.handle, &shown)
            {
                self.input_consumed = true;
                match handle.decide(shown, action) {
                    Ok(_) => {
                        self.decision = None;
                        self.decision_open = false;
                    }
                    Err(e) => self.problem = Some(e.to_string()),
                }
            }
        });
        if !open {
            self.decision_open = false;
            self.decision = None;
            if let Some(handle) = &self.handle {
                handle.hide_decision();
            }
        }
    }
    fn recovery(&mut self, ctx: &egui::Context, view: &AccountView) {
        egui::CentralPanel::default().show(ctx,|ui|{
            ui.heading("Сохраните слова восстановления");
            ui.label("Это один аккаунт для всех собеседников. Запишите слова отдельно от компьютера.");
            ui.label("Повторного показа не будет. Не отправляйте слова другим людям.");
            ui.add_space(12.0);
            ui.allocate_ui_with_layout(egui::vec2(ui.available_width(),180.0),egui::Layout::top_down(egui::Align::LEFT),|ui|{
                if let Some(secret)=&self.secret {
                    if self.reveal{ui.label(secret.as_str());}
                    else{ui.label("Слова скрыты");let response=ui.button("Показать слова");qualify_widget!(self,"recovery-reveal",response);if response.clicked(){self.reveal=true;}}
                }else{ui.label("Аккаунт уже создан. Слова не показываются повторно; продолжайте, только если сохранили их при создании.");}
            });
            ui.add_enabled_ui(self.reveal || self.secret.is_none(),|ui|{let response=ui.checkbox(&mut self.saved,"Я сохранил слова отдельно");qualify_widget!(self,"recovery-saved",response);});
            let shown=view.decision.as_ref().and_then(|d|self.gesture_decision.as_ref().filter(|s|s.generation()==d.offer.generation())).cloned();
            let response=ui.push_id(("recovery-continue",view.decision.as_ref().map(|d|d.offer.generation())),|ui|ui.add_enabled(self.saved && shown.is_some() && !self.input_consumed && !self.closing,egui::Button::new("Продолжить"))).inner;
            qualify_widget!(self,"recovery-continue",response);
            if response.clicked()
                && let (Some(handle),Some(shown))=(&self.handle,shown) {
                self.input_consumed=true;
                match handle.decide(&shown,Decision::Accept){Ok(_)=>{self.secret=None;self.reveal=false;self.decision=None;},Err(e)=>self.problem=Some(e.to_string())}
            }
        });
    }
    fn close_dialog(&mut self, ctx: &egui::Context) {
        if !self.close_prompt {
            return;
        }
        egui::Window::new("Закрыть Kilogram?").id(egui::Id::new("close-review")).collapsible(false).resizable(false).show(ctx,|ui|{
            ui.label("Черновики сохраняются на этом устройстве. После открытия они останутся в своих переписках и не будут отправлены автоматически.");
            if self.pending.values().any(SendPresentation::blocks_new_message){ui.label("Исходная отправка ещё проверяется. Закрытие не создаст повторную отправку; её очередь и статус проверяются отдельно.");}
            if self.secret.is_some(){ui.label("Сохранение слов восстановления не подтверждено. Повторного показа не будет.");}
            if self.draft_close.is_some()||self.close_after_draft_action {
                ui.spinner();ui.label("Сохраняю последние правки…");
                let back=ui.button("Вернуться");qualify_widget!(self,"close-back",back);if back.clicked(){self.cancel_draft_close();}
                return;
            }
            if let Some(error)=self.draft_close_error.clone(){
                ui.colored_label(ui.visuals().warn_fg_color,safe(&error));
                ui.label("После закрытия может вернуться предыдущий сохранённый текст. Неопределённая запись могла завершиться; удаление черновика не подтверждено.");
                let retry=ui.button("Повторить сохранение и закрыть");qualify_widget!(self,"close-confirm",retry);if retry.clicked(){self.start_close_save();}
                let back=ui.button("Вернуться");qualify_widget!(self,"close-back",back);if back.clicked(){self.cancel_draft_close();}
                let unsaved=ui.button("Закрыть без гарантии сохранения последних правок");qualify_widget!(self,"close-unsaved",unsaved);if unsaved.clicked(){self.draft_flush_confirmed=false;self.draft_explicit_unsaved=true;self.initiate_close();}
                return;
            }
            ui.horizontal(|ui|{
                let back=ui.button("Вернуться");let close=ui.button("Сохранить черновики и закрыть");
                qualify_widget!(self,"close-back",back);qualify_widget!(self,"close-confirm",close);
                if back.clicked(){self.cancel_draft_close();}
                if close.clicked(){self.start_close_save();}
            });
        });
    }
}
fn editor_id(key: &str) -> egui::Id {
    egui::Id::new(("account-draft", key))
}
fn invitation_clipboard(ctx: &egui::Context, text: &str, private_qualification: bool) {
    // The opt-in disposable adapter already delivers the exact invitation over
    // its private pipe. It must not replace the human's system clipboard.
    if !private_qualification {
        ctx.copy_text(text.to_owned());
    }
}
fn history_message(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.set_max_width(ui.available_width().min(520.0));
    // Message rows inherit a horizontal layout for incoming/outgoing alignment.
    // Explicit wrapping keeps that layout from extending a long label offscreen.
    ui.add(egui::Label::new(text).wrap())
}
fn composer_can_send(ready: bool, draft: &Draft) -> bool {
    ready && !draft.is_empty() && (draft.reply.is_none() || draft.text.len() <= kilogram_protocol::replies_v1::MAX_TEXT)
}
fn focus_composer(
    pending: &mut Option<(String, u64)>,
    key: &str,
    epoch: u64,
    displayed: bool,
    response: &egui::Response,
) {
    match pending {
        Some((wanted, generation)) if wanted == key && *generation == epoch => {
            if displayed && !response.ctx.input(|i| i.pointer.any_down()) {
                response.request_focus();
                *pending = None;
            }
        }
        Some(_) => *pending = None,
        None => {}
    }
}
fn contact_hit(
    ctx: &egui::Context,
    pos: egui::Pos2,
    rect: egui::Rect,
    layer: egui::LayerId,
) -> bool {
    rect.contains(pos) && ctx.layer_id_at(pos) == Some(layer)
}
fn send_button(
    ui: &mut egui::Ui,
    enabled: bool,
    context: &str,
    generation: u64,
    revision: u64,
) -> egui::Response {
    ui.push_id(("send", context, generation, revision), |ui| {
        ui.add_enabled(enabled, egui::Button::new("Отправить"))
    })
    .inner
}
fn cancel_button(
    ui: &mut egui::Ui,
    generation: u64,
    shown: Option<u64>,
    blocked: bool,
) -> egui::Response {
    ui.push_id(("cancel-unresolved", generation), |ui| {
        ui.add_enabled(
            !blocked && shown == Some(generation),
            egui::Button::new("Отменить приглашение"),
        )
    })
    .inner
}
fn history_button(
    ui: &mut egui::Ui,
    label: &str,
    context: &str,
    action: &str,
    page: Option<u64>,
    enabled: bool,
) -> egui::Response {
    ui.scope_builder(
        egui::UiBuilder::new().id(("account-history-action", context, action, page)),
        |ui| ui.add_enabled(enabled, egui::Button::new(label)),
    )
    .inner
}
fn history_scroller(context: &str, height: f32, follow_end: bool) -> egui::ScrollArea {
    // egui 0.33 uses its PREVIOUS interact_rect for content dragging. When
    // history controls appear above a shrinking viewport, that drag surface
    // can cover their current buttons. Desktop wheel/bar scrolling avoids
    // this stale content-drag capture; it changes no history/cursor predicate.
    egui::ScrollArea::vertical()
        .id_salt(("history", context))
        .max_height(height.max(100.0))
        .stick_to_bottom(follow_end)
        .scroll_source(
            egui::scroll_area::ScrollSource::SCROLL_BAR
                | egui::scroll_area::ScrollSource::MOUSE_WHEEL,
        )
}
// Used by the real decision card and RawInput interleaving tests. A number is
// only a rendering eligibility check; the facade still consumes the full opaque
// ticket under the current Local/CAS boundary.
fn decision_buttons(
    ui: &mut egui::Ui,
    generation: u64,
    shown: Option<u64>,
    blocked: bool,
    migration: bool,
) -> (Option<Decision>, [egui::Response; 2]) {
    let fresh = ui.input(|i| {
        !i.events
            .iter()
            .any(|e| matches!(e, egui::Event::Key { repeat: true, .. }))
    });
    let eligible = shown == Some(generation) && fresh && !blocked;
    ui.push_id(("exact-decision-actions", generation), |ui| {
        ui.horizontal(|ui| {
            let accept = ui.add_enabled(
                eligible,
                egui::Button::new(if migration {
                    "Открыть прежнюю переписку"
                } else {
                    "Разрешить переписку"
                }),
            );
            let decline = ui.add_enabled(eligible, egui::Button::new("Отклонить"));
            let action = if accept.clicked() {
                Some(Decision::Accept)
            } else if decline.clicked() {
                Some(Decision::Decline)
            } else {
                None
            };
            (action, [accept, decline])
        })
        .inner
    })
    .inner
}
fn safe(text: &str) -> String {
    text.chars().flat_map(|c|if c.is_control() || matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'){c.escape_default().collect::<Vec<_>>()}else{vec![c]}).collect()
}

impl eframe::App for AccountDesktopApp {
    fn persist_egui_memory(&self) -> bool {
        false
    }
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let observation_changed = self.reading.native_focus != input.focused
            || input.events.iter().any(|event| matches!(event,
                egui::Event::PointerButton { pressed: true, .. }
                | egui::Event::Key { pressed: true, .. }
                | egui::Event::MouseWheel { .. }));
        if observation_changed && let Some(handle) = &self.handle {
            handle.notification_visibility(None);
        }
        self.reading.native_focus = input.focused;
        #[cfg(debug_assertions)]
        if let Some(q) = &mut self.qualification {
            let sensitive = self.secret.is_some()
                || self.scope_recovery_open || self.account_restore.sensitive()
                || self
                    .view
                    .as_ref()
                    .is_some_and(|v| v.lifecycle == Lifecycle::SavingRecovery);
            if let Err(e) = q.begin(ctx, input, sensitive) {
                q.reject(&e.to_string());
                self.problem = Some(format!("Qualification refused: {e}"));
                self.initiate_close();
            }
        }
        #[cfg(debug_assertions)]
        if let Some(command) = self.qualification.as_mut().and_then(qualification::Qualification::take_notification)
            && !self.notification_model(command)
            && let Some(q) = &mut self.qualification
        {
            q.reject("Notification model disabled or invalid input");
            self.initiate_close();
        }
        let Some(next) = self.frame.checked_add(1) else {
            self.initiate_close();
            input.events.clear();
            return;
        };
        self.frame = next;
        self.gesture_target = self.target.clone();
        self.groups.freeze_gesture(input);
        self.reading.ingress(input);
        self.gesture_decision = self.decision.clone();
        self.gesture_cancel = self.cancel.clone();
        self.input_consumed = false;
        if self.scope_recovery_open || self.account_restore.open {
            self.ime.clear();
            self.composer_at_ingress = false;
            self.selection_input = false;
            self.send_key = false;
            self.input_consumed = true;
            return;
        }
        if self.image_viewer.covered(self.frame) {
            let dismiss = input.events.iter().any(|event| matches!(event,
                egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, .. }));
            if dismiss { self.image_viewer.close(ctx, self.frame, true); }
            input.events.retain(|event| !matches!(event,
                egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Ime(_)));
            self.input_consumed = true;
            self.send_key = false;
        }
        let editing_frozen = self.closing
            || self.close_prompt
            || self.forwarding.open()
            || self.notifications.covered()
            || self.image_viewer.covered(self.frame)
            || input.viewports.get(&input.viewport_id).is_some_and(|v| {
                v.events
                    .iter()
                    .any(|e| matches!(e, egui::ViewportEvent::Close))
            });
        if editing_frozen {
            self.ime.clear();
            input.events.retain(|e| {
                !matches!(
                    e,
                    egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Ime(_)
                )
            });
        }
        self.search_ingress(ctx, input, editing_frozen);
        self.conversation_files_ingress(ctx, input, editing_frozen);
        let focused = ctx.memory(|m| m.focused());
        let prior_editor = self.last_editor.clone().filter(|key| {
            !editing_frozen && !self.conversation_files.open()
                && focused
                    == Some(if key == kilogram_first_dialog::composer::UNBOUND {
                        egui::Id::new("unbound-draft")
                    } else {
                        editor_id(key)
                    })
        });
        self.composer_at_ingress = prior_editor.is_some();
        self.send_key = false;
        let ime_frame = self.ime.waiting()
            || input
                .events
                .iter()
                .any(|e| matches!(e, egui::Event::Ime(_)));
        let mut retained = Vec::with_capacity(input.events.len());
        for event in std::mem::take(&mut input.events) {
            if let egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                ..
            } = &event
            {
                if let Some(choice) = self
                    .contact_rects
                    .iter()
                    .find(|(rect, layer, _)| {
                        !editing_frozen && contact_hit(ctx, *pos, *rect, *layer)
                    })
                    .map(|(_, _, choice)| choice.clone())
                {
                    let key = choice.key();
                    self.choose(&choice);
                    self.pointer_selected = Some(key);
                }
            }
            match &event {
                egui::Event::Ime(event) if prior_editor.is_some() || self.ime.waiting() => {
                    match event {
                        egui::ImeEvent::Enabled => {}
                        egui::ImeEvent::Disabled => self.ime.clear(),
                        egui::ImeEvent::Preedit(text) => {
                            self.ime
                                .preedit(text, prior_editor.as_deref(), self.navigation_epoch)
                        }
                        egui::ImeEvent::Commit(text) => {
                            let same = self
                                .ime
                                .commit(prior_editor.as_deref(), self.navigation_epoch)
                                && (self.active == prior_editor
                                    || self.active.is_none()
                                        && prior_editor.as_deref()
                                            == Some(kilogram_first_dialog::composer::UNBOUND));
                            if text != "\n" && text != "\r" {
                                if same {
                                    retained.push(egui::Event::Text(text.clone()));
                                } else {
                                    self.unbound.append(text);
                                }
                            }
                        }
                    }
                    continue;
                }
                egui::Event::Text(text) | egui::Event::Paste(text) => {
                    self.ime.clear();
                    if prior_editor.is_some()
                        && (self.selection_input
                            || prior_editor.as_deref()
                                != Some(kilogram_first_dialog::composer::UNBOUND)
                                && (self.target.is_none() || prior_editor != self.active))
                    {
                        self.unbound.append(text);
                        continue;
                    }
                }
                egui::Event::Key {
                    key: egui::Key::Enter,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } => {
                    if prior_editor.is_some() {
                        if ime_frame {
                            continue;
                        }
                        if !modifiers.shift
                            && prior_editor.as_deref()
                                != Some(kilogram_first_dialog::composer::UNBOUND)
                        {
                            self.send_key = !*repeat && self.target.is_some();
                            continue;
                        }
                    }
                }
                egui::Event::Key {
                    key: egui::Key::Escape,
                    pressed: true,
                    ..
                } => self.ime.clear(),
                egui::Event::Key {
                    key:
                        egui::Key::ArrowUp
                        | egui::Key::ArrowDown
                        | egui::Key::ArrowLeft
                        | egui::Key::ArrowRight
                        | egui::Key::Backspace
                        | egui::Key::Delete,
                    ..
                } if ime_frame && prior_editor.is_some() => continue,
                _ => {}
            }
            retained.push(event);
        }
        input.events = retained;
    }
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.paint(ctx);
        self.run_file_picker(frame);
    }
}
impl AccountDesktopApp {
    fn paint(&mut self, ctx: &egui::Context) {
        self.drawn_contacts.clear();
        self.drawn_cancel = None;
        #[cfg(debug_assertions)]
        if let Some(q) = &mut self.qualification {
            q.clear_widgets();
        }
        egui::TopBottomPanel::top("account-header").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Kilogram");
                let help = ui.button("Помощь и состояние");
                qualify_widget!(self, "help-open", help);
                if help.clicked() {
                    self.input_consumed = true;
                    self.help_open = true;
                }
                if self.view.as_ref().is_some_and(|view| view.lifecycle == Lifecycle::Ready) && !self.closing {
                    self.notification_controls(ui);
                    let forwards = ui.button("Пересылка…");
                    qualify_widget!(self, "forward-resume", forwards);
                    if forwards.clicked() {
                        self.open_forwarding();
                    }
                }
            });
        });
        if !self.forwarding.open() && !self.image_viewer.covered(self.frame) && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.help_open = false;
            self.details_open = false;
            if self.archive.open() {
                if let Some(focus) = self.archive.cancel(self.handle.as_ref()) {
                    ctx.memory_mut(|memory| memory.request_focus(focus));
                }
                self.input_consumed = true;
            }
            if self.decision_open {
                self.decision_open = false;
                self.decision = None;
                self.gesture_decision = None;
                if let Some(handle) = &self.handle {
                    handle.hide_decision();
                }
            }
            if self.add_open {
                self.add_open = false;
                self.add_invite.zeroize();
            }
            if self.close_prompt {
                self.cancel_draft_close();
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.close_report.is_none() && self.handle.is_some() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if !self.closing && !self.account_restore.busy() {
                    self.advance_navigation();
                    self.target = None;
                    self.decision = None;
                    self.gesture_target = None;
                    self.gesture_decision = None;
                    self.close_return = self
                        .view
                        .as_ref()
                        .and_then(|v| {
                            v.contacts
                                .iter()
                                .flat_map(|c| &c.conversations)
                                .find(|c| self.active.as_ref() == Some(&c.choice.key()))
                        })
                        .map(|c| c.choice.clone());
                    if let Some(handle) = &self.handle {
                        if let Err(e) = handle.revoke_views() {
                            self.problem = Some(e.to_string());
                        }
                    }
                    if self.secret.is_some()
                        || self
                            .pending
                            .values()
                            .any(SendPresentation::blocks_new_message)
                    {
                        self.close_prompt = true;
                    } else {
                        self.start_close_save();
                    }
                }
            } else {
                let ready = self.exit_requested && !self.image_viewer.running()
                    && self.notifications.can_exit();
                #[cfg(debug_assertions)]
                let ready = ready && self.qualification.as_ref().is_none_or(|q| q.joined());
                self.exit_requested = true;
                if self.handle.is_some() && !ready {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.closing = true;
                }
            }
        }
        let view = self.view.clone();
        if let Some(view) = &view {
            match view.lifecycle {
                Lifecycle::Welcome => {
                    self.welcome(ctx, view);
                }
                Lifecycle::SavingRecovery => self.recovery(ctx, view),
                Lifecycle::MigrationReview => {
                    egui::CentralPanel::default().show(ctx,|ui|{ui.heading("Открытие прежнего аккаунта");ui.label("Прежние ключи и переписка сохранятся. Переход возможен только для поддержанного и корректно закрытого профиля.");});
                    self.decision_panel(ctx, view);
                }
                Lifecycle::Ready => {
                    self.sidebar(ctx, view);
                    if self.selection_input && self.composer_at_ingress {
                        let text = ctx.input_mut(|i| {
                            let mut text = Vec::new();
                            i.events.retain(|e| match e {
                                egui::Event::Text(s) | egui::Event::Paste(s) => {
                                    text.push(s.clone());
                                    false
                                }
                                _ => true,
                            });
                            text
                        });
                        for text in text {
                            self.unbound.append(&text);
                        }
                        self.send_key = false;
                    }
                    self.reading_begin(view);
                    self.search_begin_frame(ctx);
                    self.reply_begin_frame();
                    self.conversation_files_begin_frame(ctx);
                    if self.groups.selected.is_some() {
                        self.group_chat(ctx, view);
                    } else {
                        self.chat(ctx, view);
                    }
                    self.add_panel(ctx);
                    self.group_create_window(ctx);
                    self.decision_panel(ctx, view);
                    self.finish_reading_frame(ctx);
                    self.forward_window(ctx, view);
                }
                Lifecycle::Opening | Lifecycle::Creating => {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.heading("Kilogram");
                        ui.spinner();
                        ui.label(safe(&view.notice));
                    });
                }
                Lifecycle::Closing => {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.heading("Завершаю работу…");
                        ui.spinner();
                        ui.label("Сохраняю состояние и закрываю собственные процессы.");
                    });
                }
                Lifecycle::Closed | Lifecycle::Failed => {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.heading(if view.lifecycle == Lifecycle::Closed {
                            "Работа завершена"
                        } else {
                            "Операция не завершена"
                        });
                        ui.label("Аккаунт не пересоздавался. Проверьте статус черновиков и исходной отправки.");
                        if ui.button("Закрыть окно").clicked() {
                            self.initiate_close();
                        }
                    });
                }
            }
            if !self.close_prompt
                && !self.closing
                && (view.lifecycle == Lifecycle::SavingRecovery || self.decision_open)
                && let Some(card) = &view.decision
                && let Some(handle) = &self.handle
            {
                if let Ok(presented) = handle.present_decision(&card.offer, self.frame) {
                    self.decision = Some(presented);
                } else {
                    self.decision = None;
                }
            } else {
                self.decision = None;
            }
            if !self.close_prompt
                && !self.closing
                && view.lifecycle == Lifecycle::Ready
                && let Some(target) = &view.selected
                && self.active.as_ref() == Some(&target.key())
                && let Some(handle) = &self.handle
            {
                if let Ok(presented) = handle.present_target(target, self.frame) {
                    self.target = Some(presented);
                } else {
                    self.target = None;
                }
            }
            self.displayed_contacts = std::mem::take(&mut self.drawn_contacts);
            self.cancel = if !self.closing
                && !self.close_prompt
                && !self.help_open
                && !self.add_open
                && self.problem.is_none()
            {
                self.drawn_cancel.take().and_then(|offer| {
                    self.handle
                        .as_ref()
                        .and_then(|handle| handle.present_cancel(&offer, self.frame).ok())
                })
            } else {
                None
            };
        } else {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.heading("Kilogram");
                ui.label("Открываю приложение…");
            });
        }
        self.paint_image(ctx, view.as_ref());
        self.close_dialog(ctx);
        let _ = self.help_panel(ctx);
        if !self.scope_recovery_open && !self.account_restore.open {
            self.notification_overlay(ctx, view.as_ref());
        }
        if let Some(problem) = self.problem.clone() {
            egui::Window::new("Состояние операции").id(egui::Id::new("operation-problem")).collapsible(true).show(ctx,|ui|{ui.label("Операция не подтверждена. Сохранённая история и прежние отправки не заменены.");ui.collapsing("Подробности",|ui|{ui.label(safe(&problem));});let acknowledge=ui.button("Понятно");qualify_widget!(self,"problem-ack",acknowledge);if acknowledge.clicked(){self.problem=None;self.input_consumed=true;}});
        }
        // Consume views AFTER this frame's widgets/gestures. New offers cannot
        // acquire the input that was delivered for the previous frame.
        #[cfg(debug_assertions)]
        {
            if let Some(view) = &view {
                self.qualify_snapshot(ctx, view);
            }
            if let Some(q) = &mut self.qualification {
                q.end_paint(ctx);
            }
        }
        self.publish_drafts();
        self.receive(ctx);
        if view.as_ref().is_some_and(|view| view.lifecycle == Lifecycle::Ready) && !self.closing {
            self.notification_frame_end(ctx);
        }
        self.sync_drafts();
        self.poll_draft_operations();
        self.selection_input = false;
        if self.closing {
            if self.image_viewer.running() {
                ctx.request_repaint_after(Duration::from_millis(32));
                return;
            }
            if !self.notifications.can_exit() {
                ctx.request_repaint_after(Duration::from_millis(32));
                return;
            }
            if let Some(report) = &self.close_report {
                if report.clean() || self.exit_requested {
                    if self.notifications.cleanup_failed() {
                        self.outcome.store(false, Ordering::Release);
                    }
                    #[cfg(debug_assertions)]
                    if let Some(q) = &mut self.qualification {
                        match q.finish(
                            report,
                            self.draft_flush_confirmed,
                            self.draft_explicit_unsaved,
                            self.notifications.cleanup_failed(),
                        ) {
                            Ok(true) => {}
                            Ok(false) => {
                                ctx.request_repaint_after(Duration::from_millis(20));
                                return;
                            }
                            Err(e) => {
                                self.outcome.store(false, Ordering::Release);
                                self.problem = Some(e.to_string());
                            }
                        }
                    }
                    self.exit_requested = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(20));
            }
        } else if self
            .view
            .as_ref()
            .is_some_and(|v| v.lifecycle == Lifecycle::Ready)
        {
            ctx.request_repaint_after(Duration::from_secs(2));
        }
    }
}

impl AccountDesktopApp {
    fn prepare_recovery_room(
        &mut self,
        ui: &mut egui::Ui,
        room: &kilogram_cli::peer_app::RoomPreparationView,
        generation: u64,
    ) {
        use kilogram_cli::peer_app::RoomPreparationAction as Choice;
        ui.label(safe(&room.title));
        let mut action = None;
        if room.legacy.is_none() && (room.listener.is_some()
            || (!room.creator || room.policy.is_some()) && !room.policy.as_ref().is_some_and(|policy| policy.ready))
        {
            let allowed = room.listener.is_some();
            let text = if allowed { "Прекратить подготовку этой комнаты" } else { "Разрешить подготовку этой комнаты" };
            let button = ui.push_id((&room.room, room.head.id, &room.listener), |ui| {
                ui.add_enabled(self.recovery_discovery_action.is_none(), egui::Button::new(text))
            }).inner;
            qualify_widget!(self, format!("recovery-room-listen-{}", room.room), button);
            if button.clicked() {
                action = Some(Choice::Listen { head: room.head, previous: room.listener.clone(), allowed: !allowed });
            }
        }
        if let Some(legacy) = &room.legacy {
            use kilogram_cli::peer_app::{LegacyRoomPreparationAction as LegacyAction, LegacyRoomPreparationState as State};
            ui.small(match legacy.state {
                State::ChooseHolder => "Выберите хранителя для этой существующей комнаты.",
                State::Invitation => "Создатель предложил подготовить независимое удостоверение в этой же комнате.",
                State::WaitingForPlan => "Новое удостоверение подготовлено. Ожидается состав для подтверждения.",
                State::PlanReady => "Проверьте выбор. После подтверждения смена участия ожидает решения остальных.",
                State::AwaitingParticipants => "Ваше согласие сохранено. Ожидаются остальные участники.",
                State::Applying => "Смена участия ещё выполняется. Доступна сохранённая история.",
            });
            for selected in &legacy.actions {
                let (label, id, displayed) = match selected {
                    LegacyAction::SelectHolder { seat, displayed } =>
                        (format!("Хранитель — участник {}", seat + 1), format!("holder-{}", seat + 1), displayed),
                    LegacyAction::SelectLocalSeat { displayed } =>
                        ("Подготовить своё удостоверение".to_owned(), "seat".to_owned(), displayed),
                    LegacyAction::ConfirmPlan { displayed } =>
                        ("Подтвердить состав комнаты".to_owned(), "plan".to_owned(), displayed),
                };
                let response = ui.push_id((&room.room, room.head.id, generation, displayed), |ui| {
                    ui.add_enabled(self.recovery_discovery_action.is_none(), egui::Button::new(label))
                }).inner;
                qualify_widget!(self, format!("recovery-legacy-room-{}-{id}", room.room), response);
                if response.clicked() {
                    action = Some(Choice::Legacy { head: room.head, generation, selected: selected.clone() });
                }
            }
        } else if let Some(policy) = &room.policy {
            ui.small(format!("Хранитель восстановления — участник {}", policy.holder_position));
            if policy.allow_cut {
                ui.small("При потере публикаций читатель, хранитель и новый издатель отдельно подтверждают видимый разрыв.");
            }
            if let Some(displayed) = &policy.displayed {
                ui.small("Хранитель сможет проверить преемственность места в этой комнате. Состав и текущие права сохраняются до отдельного решения о замене.");
                let approve = ui.push_id((&room.room, displayed), |ui| {
                    ui.add_enabled(self.recovery_discovery_action.is_none() && room.listener.is_some(), egui::Button::new("Подтвердить подготовку"))
                }).inner;
                qualify_widget!(self, format!("recovery-room-policy-{}", room.room), approve);
                if approve.clicked() {
                    action = Some(Choice::Approve { displayed: displayed.clone() });
                }
            } else if policy.approved {
                ui.small(if policy.ready { "Маршрут восстановления подготовлен" } else { "Ожидается подтверждение участников и маршрута" });
            }
            if let Some(scope) = policy.scope {
                let mut allowed = policy.allowed;
                let entry = ui.push_id((&room.room, room.head.id, generation), |ui| {
                    ui.add_enabled(self.recovery_discovery_action.is_none(), egui::Checkbox::new(&mut allowed, "Разрешить поиск этой комнаты"))
                }).inner;
                qualify_widget!(self, format!("recovery-room-permission-{}", room.room), entry);
                if entry.changed() && let Some(handle) = &self.handle {
                    match handle.recovery_contact_permission(generation, allowed, scope) {
                        Ok(action) => self.recovery_discovery_action = Some(action),
                        Err(error) => self.problem = Some(error.to_string()),
                    }
                }
            }
        } else if room.creator && !room.holders.is_empty() {
            ui.small("Выбранный участник будет хранителем восстановления этой комнаты. Для подготовки потребуется согласие всех участников.");
            ui.add_enabled_ui(self.recovery_discovery_action.is_none(), |ui| {
                let permission_id = egui::Id::new((&room.room, room.head.id, "allow-cut"));
                let mut allow_cut = false;
                if room.channel {
                    allow_cut = ui.data_mut(|memory| memory.get_temp(permission_id).unwrap_or(false));
                    let permission = ui.push_id(permission_id, |ui| ui.checkbox(&mut allow_cut,
                        "Разрешить продолжение после отдельного согласия на разрыв")).inner;
                    qualify_widget!(self, format!("recovery-room-allow-gap-{}", room.room), permission);
                    if permission.changed() { ui.data_mut(|memory| memory.insert_temp(permission_id, allow_cut)); }
                }
                let choices = ui.menu_button("Выбрать хранителя", |ui| {
                    for holder in &room.holders {
                        let option = ui.push_id((&room.room, room.head.id, &holder.leaf), |ui| {
                            ui.button(format!("Участник {}", holder.position))
                        }).inner;
                        qualify_widget!(self, format!("recovery-room-holder-{}-{}", room.room, holder.position), option);
                        if option.clicked() {
                            action = Some(Choice::Prepare { head: room.head, holder: holder.leaf.clone(), allow_cut });
                            ui.close();
                        }
                    }
                });
                qualify_widget!(self, format!("recovery-room-holder-list-{}", room.room), choices.response);
            });
        }
        if let Some(request) = action && let Some(handle) = &self.handle {
            match handle.recovery_prepare_room(room.room.clone(), request) {
                Ok(action) => self.recovery_discovery_action = Some(action),
                Err(error) => self.problem = Some(error.to_string()),
            }
        }
    }
}

impl AccountDesktopApp {
    fn restore_recovery_room(
        &mut self,
        ui: &mut egui::Ui,
        entry: &kilogram_cli::peer_app::RoomReplacementView,
        generation: u64,
    ) {
        use kilogram_cli::peer_app::RoomReplacementChoice;
        let kilogram_cli::peer_app::RecoveryScope::Room { room, leaf, revision } = entry.scope else { return; };
        let key = kilogram_first_dialog::artifact::hex(&room);
        ui.label(safe(&entry.title));
        if entry.changed {
            ui.small("Участие подтверждено. Для переписки нужно действующее соединение с участниками.");
            return;
        }
        if entry.show_permission {
            let mut allowed = entry.allowed;
            let permission = ui.push_id((room, leaf, revision, generation), |ui| {
                ui.add_enabled(self.recovery_discovery_action.is_none(), egui::Checkbox::new(&mut allowed, "Разрешить поиск этой комнаты"))
            }).inner;
            qualify_widget!(self, format!("recovery-restored-room-permission-{key}"), permission);
            if permission.changed() && let Some(handle) = &self.handle {
                match handle.recovery_contact_permission(generation, allowed, entry.scope) {
                    Ok(action) => self.recovery_discovery_action = Some(action),
                    Err(error) => self.problem = Some(error.to_string()),
                }
            }
        }
        if let Some(choice) = &entry.choice {
            let (label, stage, displayed, reader) = match choice {
                RoomReplacementChoice::ReserveCreator { displayed } => ("Найти хранителя и начать восстановление", "find", displayed, None),
                RoomReplacementChoice::ReserveMember { displayed } => ("Запросить возврат своего участия", "return-member", displayed, None),
                RoomReplacementChoice::StageMemberIssuer { displayed, place } => {
                    ui.small(format!("Запрос относится к участнику {place}"));
                    ("Подготовить возвращение участника", "stage-member", displayed, None)
                }
                RoomReplacementChoice::RenewMemberIssuer { displayed, place } => {
                    ui.small(format!("Запрос относится к участнику {place}"));
                    ("Подтвердить то же возвращение снова", "renew-member", displayed, None)
                }
                RoomReplacementChoice::ConfirmReturnedMember { displayed } => ("Подтвердить показанное участие", "confirm-member", displayed, None),
                RoomReplacementChoice::StageHolder { displayed } => ("Подготовить замену устройства создателя", "holder", displayed, None),
                RoomReplacementChoice::ApproveCreator { displayed } => ("Подтвердить показанную смену устройства", "confirm", displayed, None),
                RoomReplacementChoice::RenewHolder { displayed } => ("Продлить согласие на эту смену", "renew-holder", displayed, None),
                RoomReplacementChoice::RenewCreator { displayed } => ("Повторно подтвердить эту смену", "renew-creator", displayed, None),
                RoomReplacementChoice::ResumeReaderRequest { displayed, saved_through } => {
                    recovery_gap_prompt(ui, *saved_through);
                    ("Запросить возвращение с новой эпохи", "resume-reader-request", displayed, None)
                }
                RoomReplacementChoice::ResumeHolderOffer { displayed, saved_through } => {
                    recovery_gap_prompt(ui, *saved_through);
                    ("Подтвердить запрос читателя", "resume-holder-offer", displayed, None)
                }
                RoomReplacementChoice::ResumePublisherStage { displayed, saved_through } => {
                    recovery_gap_prompt(ui, *saved_through);
                    ("Подготовить возвращение читателя", "resume-publisher-stage", displayed, None)
                }
                RoomReplacementChoice::ResumePublisherRenew { displayed, saved_through } => {
                    recovery_gap_prompt(ui, *saved_through);
                    ("Подтвердить тот же переход снова", "resume-publisher-renew", displayed, None)
                }
                RoomReplacementChoice::ResumeHolderConfirm { displayed, saved_through } => {
                    recovery_gap_prompt(ui, *saved_through);
                    ("Подтвердить переход читателя", "resume-holder-confirm", displayed, None)
                }
                RoomReplacementChoice::ResumeReaderConfirm { displayed, saved_through } => {
                    recovery_gap_prompt(ui, *saved_through);
                    ("Подтвердить возвращение", "resume-reader-confirm", displayed, None)
                }
                RoomReplacementChoice::RequestCut { displayed, saved_through } => {
                    recovery_gap_prompt(ui, *saved_through);
                    ("Запросить продолжение с разрывом", "request-cut", displayed, None)
                }
                RoomReplacementChoice::ApproveCut { displayed, saved_through, reader_position } => {
                    ui.small(format!("Читатель — участник {reader_position}"));
                    recovery_gap_prompt(ui, *saved_through);
                    ("Подтвердить показанную границу читателя", "approve-cut", displayed, Some(*reader_position))
                }
            };
            let button = ui.push_id((&key, stage, displayed, generation), |ui| {
                ui.add_enabled(self.recovery_discovery_action.is_none(), egui::Button::new(label))
            }).inner;
            if let Some(position) = reader {
                qualify_widget!(self, format!("recovery-room-{stage}-{key}-{position}"), button);
            } else {
                qualify_widget!(self, format!("recovery-room-{stage}-{key}"), button);
            }
            if button.clicked() && let Some(handle) = &self.handle {
                match handle.recovery_replace_room(generation, entry.scope, choice.clone()) {
                    Ok(action) => self.recovery_discovery_action = Some(action),
                    Err(error) => self.problem = Some(error.to_string()),
                }
            }
        } else if entry.allowed {
            ui.small("Ожидается подтверждение для этой комнаты.");
        }
    }
}

fn recovery_gap_prompt(ui: &mut egui::Ui, saved_through: Option<u32>) {
    ui.small("Прежние публикации остаются в истории. Более поздние могли не дойти. В канале будет отмечен разрыв.");
    if let Some(position) = saved_through {
        ui.small(format!("На этом отрезке последней сохранена публикация {position}"));
    }
}
