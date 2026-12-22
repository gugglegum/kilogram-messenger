//! Presents local settings and a read-only card while the Windows boundary runs off the GUI thread.
use super::*;
use std::time::Instant;

const PENDING: Duration = Duration::from_secs(30);
const STOP_BOUND: Duration = Duration::from_secs(2);
#[cfg(windows)]
const PROBE_BOUND: Duration = Duration::from_millis(750);
type Event = [u8; 32];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Disabled,
    DefaultProfile,
    #[cfg(windows)]
    Registered,
    Unavailable,
    #[cfg(debug_assertions)]
    Modeled,
    #[cfg(debug_assertions)]
    HeldProbe,
}

/// The probe owns no right to bind an AppID or register a class factory.
#[cfg(windows)]
pub(super) fn bounded_probe(
    probe: impl FnOnce() -> Option<bool> + Send + 'static,
) -> (Option<bool>, Option<std::thread::JoinHandle<()>>) {
    let deadline = Instant::now() + PROBE_BOUND;
    let (result, wait) = std::sync::mpsc::sync_channel(1);
    let Ok(worker) = std::thread::Builder::new()
        .name("notification-shell-probe".into())
        .spawn(move || {
            let _ = result.try_send(probe());
        }) else { return (None, None) };
    match wait.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(outcome) if Instant::now() < deadline => (outcome, None),
        _ => (None, Some(worker)),
    }
}

struct OutsideActivation {
    token: Zeroizing<String>,
    expires: Instant,
}

struct Worker {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<bool>,
    incoming: std::sync::mpsc::Receiver<OutsideActivation>,
}

#[derive(Default)]
pub(super) struct NotificationUi {
    mode: Mode,
    started: bool,
    #[cfg(windows)]
    window: Option<std::num::NonZeroIsize>,
    worker: Option<Worker>,
    probe_cleanup: Option<std::thread::JoinHandle<()>>,
    stop_at: Option<Instant>,
    failed: bool,
    settings: bool,
    pending: Option<OutsideActivation>,
    pending_visible: bool,
    in_flight: Option<u64>,
    displayed: Option<(u64, Event)>,
    prior_focus: Option<egui::Id>,
    notice: Option<&'static str>,
    #[cfg(debug_assertions)]
    modeled: Option<Arc<modeled::State>>,
}

impl NotificationUi {
    pub fn configure(
        &mut self,
        mode: Mode,
        probe_cleanup: Option<std::thread::JoinHandle<()>>,
        _cc: &eframe::CreationContext<'_>,
    ) {
        self.mode = mode;
        self.probe_cleanup = probe_cleanup;
        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            self.window = _cc
                .window_handle()
                .ok()
                .and_then(|handle| match handle.as_raw() {
                    RawWindowHandle::Win32(handle) => Some(handle.hwnd),
                    _ => None,
                });
        }
    }

    fn start(&mut self, handle: &AppHandle, ctx: &egui::Context) {
        if self.started {
            return;
        }
        self.started = true;
        let port = handle.notification_worker();
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let ctx = ctx.clone();
        let (send, incoming) = std::sync::mpsc::sync_channel(1);
        let thread = match self.mode {
            #[cfg(windows)]
            Mode::Registered => {
                let Some(window) = self.window else {
                    port.failed();
                    return;
                };
                port.start();
                std::thread::Builder::new()
                    .name("windows-notifications".into())
                    .spawn(move || {
                        use kilogram_windows_notifications::{Live, Outcome, foreground};
                        let Ok(live) = Live::open(|| !signal.load(Ordering::Acquire) && port.starting()) else {
                            port.failed();
                            return true;
                        };
                        let clean = run_worker(
                            &port,
                            &signal,
                            &ctx,
                            &send,
                            || live.activation(),
                            || foreground(window),
                            |grant| {
                                let current = || {
                                    !signal.load(Ordering::Acquire)
                                        && port.can_show(grant, foreground(window))
                                };
                                match live.show(&grant.token, grant.sound, current) {
                                    Outcome::Accepted => NotificationOutcome::Accepted,
                                    Outcome::Skipped => NotificationOutcome::Skipped,
                                    Outcome::Blocked => NotificationOutcome::Blocked,
                                    Outcome::Unknown => NotificationOutcome::Unknown,
                                }
                            },
                        );
                        live.close().is_ok() && clean
                    })
            }
            #[cfg(debug_assertions)]
            Mode::Modeled => {
                let state = Arc::new(modeled::State::default());
                self.modeled = Some(state.clone());
                port.start();
                std::thread::Builder::new()
                    .name("qualification-notifications".into())
                    .spawn(move || {
                        run_worker(
                            &port,
                            &signal,
                            &ctx,
                            &send,
                            || state.activation(),
                            || state.foreground.load(Ordering::Acquire),
                            |grant| state.show(&port, &signal, grant),
                        )
                    })
            }
            Mode::Unavailable => {
                port.failed();
                return;
            }
            _ => return,
        };
        match thread {
            Ok(thread) => {
                self.worker = Some(Worker {
                    stop,
                    thread,
                    incoming,
                })
            }
            Err(_) => handle.notification_worker().failed(),
        }
    }

    pub fn covered(&self) -> bool {
        self.settings || self.in_flight.is_some() || self.displayed.is_some()
    }

    pub fn cancel_navigation(&mut self, handle: Option<&AppHandle>) {
        if (self.in_flight.take().is_some() || self.displayed.take().is_some())
            && let Some(handle) = handle
        {
            handle.notification_close_card();
        }
        self.prior_focus = None;
    }

    pub fn stop(&mut self, handle: &Option<AppHandle>) {
        self.cancel_navigation(handle.as_ref());
        self.settings = false;
        self.pending = None;
        if let Some(worker) = &self.worker {
            worker.stop.store(true, Ordering::Release);
        }
        if self.worker.is_some() || self.probe_cleanup.is_some() {
            self.stop_at
                .get_or_insert_with(|| Instant::now() + STOP_BOUND);
        }
        if let Some(handle) = handle {
            handle.notification_worker().stop();
        }
    }

    pub fn can_exit(&mut self) -> bool {
        if self.probe_cleanup.as_ref().is_some_and(|probe| probe.is_finished())
            && let Some(probe) = self.probe_cleanup.take()
        {
            self.failed |= probe.join().is_err();
        }
        if self.worker.as_ref().is_some_and(|worker| worker.thread.is_finished())
            && let Some(worker) = self.worker.take()
        {
            self.failed |= !worker.thread.join().unwrap_or(false);
        }
        if self.worker.is_none() && self.probe_cleanup.is_none() {
            true
        } else if self
            .stop_at
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.failed = true;
            true
        } else {
            false
        }
    }

    pub fn cleanup_failed(&self) -> bool {
        self.failed
    }

    fn ask_open(&mut self, handle: &AppHandle, ctx: &egui::Context, epoch: u64) {
        let Some(value) = self.pending.take() else {
            return;
        };
        self.pending_visible = false;
        if Instant::now() >= value.expires {
            self.notice = Some("Уведомление устарело");
        } else if handle
            .notification_open(value.token.to_string(), epoch)
            .is_ok()
        {
            self.prior_focus = ctx.memory(|memory| memory.focused());
            if let Some(focus) = self.prior_focus {
                ctx.memory_mut(|memory| memory.surrender_focus(focus));
            }
            self.in_flight = Some(epoch);
            self.notice = None;
        } else {
            self.notice = Some("Уведомление больше недоступно");
        }
    }
}

impl Drop for NotificationUi {
    fn drop(&mut self) {
        if let Some(worker) = &self.worker {
            worker.stop.store(true, Ordering::Release);
        }
    }
}

fn run_worker(
    port: &NotificationWorkerPort,
    stop: &AtomicBool,
    ctx: &egui::Context,
    incoming: &std::sync::mpsc::SyncSender<OutsideActivation>,
    mut activation: impl FnMut() -> Option<String>,
    mut foreground: impl FnMut() -> bool,
    mut show: impl FnMut(&NotificationDelivery) -> NotificationOutcome,
) -> bool {
    if stop.load(Ordering::Acquire) || !port.ready() {
        return true;
    }
    while !stop.load(Ordering::Acquire) && port.live() {
        port.observe_focus(foreground());
        if let Some(token) = activation() && port.live() {
            let _ = incoming.try_send(OutsideActivation {
                token: Zeroizing::new(token),
                expires: Instant::now() + PENDING,
            });
            ctx.request_repaint();
        }
        if let Some(delivery) = port.delivery() {
            let outcome = if stop.load(Ordering::Acquire) {
                NotificationOutcome::Skipped
            } else {
                show(&delivery)
            };
            port.finish(delivery, outcome);
        }
        std::thread::park_timeout(Duration::from_millis(32));
    }
    true
}

impl AccountDesktopApp {
    pub(super) fn notification_frame_end(&mut self, ctx: &egui::Context) {
        let blocked = self.notification_blocked();
        let Some(handle) = &self.handle else { return };
        if !self.closing {
            self.notifications.start(handle, ctx);
        }
        let panel = &mut self.notifications;
        if let Some(worker) = &panel.worker
            && handle.notification_worker().live()
            && let Ok(value) = worker.incoming.try_recv()
        {
            if panel.pending.is_some() || panel.in_flight.is_some() || panel.displayed.is_some() {
                panel.notice = Some("Уже открыто другое уведомление");
            } else {
                panel.pending = Some(value);
                panel.pending_visible = blocked || panel.settings;
                if !panel.pending_visible {
                    panel.ask_open(handle, ctx, self.navigation_epoch);
                }
                ctx.request_repaint();
            }
        }
        if panel
            .pending
            .as_ref()
            .is_some_and(|request| Instant::now() >= request.expires)
        {
            panel.pending = None;
            panel.pending_visible = false;
            panel.notice = Some("Уведомление устарело");
        }
        let Some(view) = handle.notifications() else {
            return;
        };
        if view.navigation_pending {
            return;
        }
        if let Some((epoch, card)) = view.card
            && epoch == self.navigation_epoch
            && (panel.in_flight == Some(epoch) || panel.displayed == Some((epoch, card.event)))
            && !blocked
            && !panel.settings
        {
            if self
                .reading
                .reply_projection()
                .is_some_and(|projection| projection > card.projection)
            {
                panel.in_flight = Some(epoch);
                panel.displayed = None;
                handle.notification_refresh(card.event, epoch);
            } else {
                let first_open = panel.displayed.is_none() && panel.in_flight.is_some();
                panel.in_flight = None;
                panel.displayed = Some((epoch, card.event));
                if first_open {
                    #[cfg(windows)]
                    if panel.mode == Mode::Registered {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    ctx.request_repaint();
                }
            }
        } else if panel.in_flight.take().is_some() || panel.displayed.take().is_some() {
            handle.notification_close_card();
            panel.notice = Some("Уведомление больше недоступно");
            restore_focus(ctx, panel.prior_focus.take());
        }
    }

    pub(super) fn notification_blocked(&self) -> bool {
        !self.image_can_open()
            || self.file_export.is_some()
            || self.ime.waiting()
            || self.search.reply_surface().0
            || self.replies.is_open()
            || self.conversation_files.open()
    }

    #[cfg(debug_assertions)]
    pub(super) fn notification_model(
        &mut self,
        command: super::qualification::NotificationCommand,
    ) -> bool {
        let Some(model) = &self.notifications.modeled else {
            return false;
        };
        use super::qualification::NotificationCommand;
        match command {
            NotificationCommand::Activate => {
                model.activation_requested.store(true, Ordering::Release)
            }
            NotificationCommand::Set {
                foreground,
                outcome,
            } => {
                if outcome > 2 {
                    return false;
                }
                model.foreground.store(foreground, Ordering::Release);
                model.outcome.store(outcome, Ordering::Release);
            }
            NotificationCommand::HoldShow { held } => model.hold_show.store(held, Ordering::Release),
            NotificationCommand::HoldReply { kind } => {
                return self.handle.as_ref().is_some_and(|handle| handle.hold_notification_reply(kind));
            }
        }
        true
    }

    #[cfg(debug_assertions)]
    pub(super) fn notification_observation(&self) -> serde_json::Value {
        let panel = &self.notifications;
        let model = panel.modeled.as_ref();
        if model.is_none() && panel.mode != Mode::Unavailable {
            return serde_json::Value::Null;
        }
        let handle = self.handle.as_ref();
        let view = handle.and_then(AppHandle::notifications);
        let outcome = view
            .as_ref()
            .and_then(|view| view.attempted)
            .map(|result| match result {
                NotificationOutcome::Accepted => "accepted",
                NotificationOutcome::Skipped => "skipped",
                NotificationOutcome::Blocked => "blocked",
                NotificationOutcome::Unknown => "unknown",
            });
        let body = view
            .as_ref()
            .and_then(|view| view.card.as_ref())
            .filter(|(epoch, card)| panel.displayed == Some((*epoch, card.event)))
            .map(|(_, card)| &card.body);
        let records = model.and_then(|m| m.records.lock().ok().map(|records| records.clone())).unwrap_or_default();
        let availability = view.as_ref().map(|view| match view.availability {
            NotificationAvailability::Unregistered => "unregistered",
            NotificationAvailability::Available => "available",
            NotificationAvailability::Blocked => "blocked",
            NotificationAvailability::Failed => "failed",
        });
        serde_json::json!({"modeled":model.is_some(), "attempts":model.map_or(0, |m| m.attempts.load(Ordering::Acquire)),
            "completed":model.map_or(0, |m| m.completed.load(Ordering::Acquire)),
            "outcome":outcome,"pending":panel.pending_visible,"open":panel.displayed.map(|(_, event)| kilo_hex(&event)),
            "body":body,"records":records,"availability":availability,
            "settings_pending":view.as_ref().is_some_and(|view| view.busy),
            "settings_refused":view.as_ref().is_some_and(|view| view.settings_refused),
            "held_reply":handle.and_then(AppHandle::held_notification_reply),
            "navigation_pending":view.as_ref().is_some_and(|view| view.navigation_pending),
            "settings_revision":view.as_ref().and_then(|view| view.preferences.as_ref()).map(|prefs| prefs.revision),
            "enabled":view.as_ref().and_then(|view| view.preferences.as_ref()).map(|prefs| prefs.enabled)})
    }

    pub(super) fn notification_controls(&mut self, ui: &mut egui::Ui) {
        let enabled = !self.notification_blocked() && !self.notifications.covered();
        let settings = ui.add_enabled(enabled, egui::Button::new("Уведомления"));
        qualify_widget!(self, "notification-settings", settings);
        if settings.clicked() {
            self.notifications.settings = true;
            self.notifications.prior_focus = ui.memory(|memory| memory.focused());
            self.input_consumed = true;
        }
        if self.notifications.pending_visible {
            let open = ui.add_enabled(enabled, egui::Button::new("Открыть уведомление"));
            qualify_widget!(self, "notification-pending-open", open);
            if open.clicked()
                && let Some(handle) = &self.handle
            {
                self.notifications
                    .ask_open(handle, ui.ctx(), self.navigation_epoch);
                self.input_consumed = true;
            }
        }
        if !self.notifications.covered()
            && let Some(notice) = self.notifications.notice
        {
            let status = ui.small(notice);
            qualify_widget!(self, "notification-status", status);
        }
    }

    pub(super) fn notification_overlay(
        &mut self,
        ctx: &egui::Context,
        account: Option<&AccountView>,
    ) {
        let Some(handle) = &self.handle else { return };
        if self.closing {
            return;
        }
        if self.notifications.settings {
            let view = handle.notifications();
            let mute = self.notification_mute_target(account);
            let modal = egui::Modal::new(egui::Id::new("notifications-settings-modal")).show(ctx, |ui| {
                ui.set_width(410.0);
                ui.heading("Уведомления");
                let privacy = ui.add(egui::Label::new(
                    "Windows узнаёт факт и время поступления. Она может сохранить уведомление в своей истории и показать его на экране блокировки. Текст уведомления — «Новое сообщение».",
                ).wrap());
                qualify_widget!(self, "notification-privacy", privacy);
                let lifetime = ui.add(egui::Label::new(
                    "Щелчок открывает сообщение в работающем клиенте. После закрытия или перезапуска старое уведомление может больше не открыться.",
                ).wrap());
                qualify_widget!(self, "notification-lifetime", lifetime);
                if let Some(view) = view {
                    ui.label(availability(view.availability));
                    if view.settings_refused { ui.label("Сохранение не подтверждено. Новые уведомления приостановлены до подтверждения настроек."); }
                    if let Some(prefs) = view.preferences {
                        let mut changes = vec![
                            ("notification-enabled", "Уведомлять о новых сообщениях", prefs.enabled, NotificationChange::Enabled(!prefs.enabled)),
                            ("notification-sound", "Звук Windows", prefs.sound, NotificationChange::Sound(!prefs.sound)),
                        ];
                        if let Some((target, label)) = mute {
                            let muted = prefs.muted(target);
                            changes.push(("notification-mute", label, muted, NotificationChange::Mute { target, muted: !muted }));
                        }
                        for (tag, label, mut checked, change) in changes {
                            let id = (tag, self.navigation_epoch, prefs.revision);
                            let response = ui.push_id(id, |ui| ui.add_enabled(!view.busy, egui::Checkbox::new(&mut checked, label))).inner;
                            qualify_widget!(self, tag, response);
                            if response.changed() && let Some(handle) = &self.handle
                                && handle.notification_settings(NotificationUpdate { revision: prefs.revision, change }).is_err()
                            {
                                self.notifications.notice = Some("Настройки изменились. Проверьте показанное состояние.");
                            }
                        }
                    } else {
                        ui.label("Настройки недоступны");
                    }
                }
                if let Some(notice) = self.notifications.notice { ui.small(notice); }
                let close = ui.button("Закрыть");
                qualify_widget!(self, "notification-settings-close", close);
                close.clicked()
            });
            if modal.inner || modal.should_close() {
                self.notifications.settings = false;
                self.input_consumed = true;
                restore_focus(ctx, self.notifications.prior_focus.take());
            }
            return;
        }
        if self.notifications.in_flight.is_some() || self.notifications.displayed.is_some() {
            let card =
                handle
                    .notifications()
                    .and_then(|view| view.card)
                    .and_then(|(epoch, card)| {
                        (self.notifications.displayed == Some((epoch, card.event))
                            && epoch == self.navigation_epoch
                            && !self.notification_blocked()
                            && self
                                .reading
                                .reply_projection()
                                .is_none_or(|projection| projection <= card.projection))
                        .then_some(card)
                    });
            let modal = egui::Modal::new(egui::Id::new("notification-card")).show(ctx, |ui| {
                ui.set_width(410.0);
                ui.heading("Сообщение из уведомления");
                if let Some(card) = card {
                    let title = self.notification_title(card.target, card.channel, account);
                    ui.label(title);
                    egui::ScrollArea::vertical()
                        .max_height(280.0)
                        .show(ui, |ui| {
                            let content = match card.body {
                                NotificationBody::Text(text) => safe(&text).to_owned(),
                                NotificationBody::File { name, size } => {
                                    format!("{} · {size} байт", safe(&name))
                                }
                                NotificationBody::Retracted => "Сообщение отозвано".into(),
                            };
                            let body = ui.label(content);
                            qualify_widget!(self, "notification-card-body", body);
                        });
                } else {
                    ui.spinner();
                }
                let back = ui.button("Назад");
                qualify_widget!(self, "notification-back", back);
                back.clicked()
            });
            if modal.inner || modal.should_close() {
                let focus = self.notifications.prior_focus;
                self.notifications.cancel_navigation(self.handle.as_ref());
                restore_focus(ctx, focus);
                self.input_consumed = true;
            }
        }
    }

    fn notification_title(
        &self,
        target: ReadingTarget,
        channel: bool,
        account: Option<&AccountView>,
    ) -> String {
        match target {
            ReadingTarget::Direct(context) => account
                .and_then(|account| {
                    account
                        .contacts
                        .iter()
                        .find(|contact| id(&contact.relationship) == Some(context.relationship))
                })
                .map_or_else(
                    || "Личная переписка".into(),
                    |contact| safe(&contact.label).to_owned(),
                ),
            ReadingTarget::Room(room) => self.groups.notification_room(room).map_or_else(
                || {
                    if channel {
                        "Канал".into()
                    } else {
                        "Группа".into()
                    }
                },
                |room| safe(&room.title).to_owned(),
            ),
        }
    }

    fn notification_mute_target(
        &self,
        _account: Option<&AccountView>,
    ) -> Option<(NotificationMuteTarget, &'static str)> {
        match self.reading.search_selection()?.target {
            ReadingTarget::Direct(context) => Some((
                NotificationMuteTarget::Contact(context.relationship),
                "Без уведомлений от этого контакта",
            )),
            ReadingTarget::Room(id) => {
                let card = self.groups.notification_room(id)?;
                Some((
                    NotificationMuteTarget::Room {
                        id,
                        channel: card.channel_audience.is_some(),
                    },
                    "Без уведомлений в этой переписке",
                ))
            }
        }
    }
}

fn id(value: &str) -> Option<Event> {
    kilogram_runtime_ipc::ordered2::id(value).ok()
}

#[cfg(debug_assertions)]
fn kilo_hex(event: &Event) -> String {
    kilogram_first_dialog::artifact::hex(event)
}

fn availability(value: NotificationAvailability) -> &'static str {
    match value {
        NotificationAvailability::Unregistered => "Эта копия не подключена к уведомлениям Windows",
        NotificationAvailability::Available => {
            "Копия подключена. Показ регулируется настройками Windows."
        }
        NotificationAvailability::Blocked => "Windows ограничивает показ уведомлений",
        NotificationAvailability::Failed => "Уведомления Windows недоступны",
    }
}

fn restore_focus(ctx: &egui::Context, focus: Option<egui::Id>) {
    if let Some(focus) = focus {
        ctx.memory_mut(|memory| memory.request_focus(focus));
    }
}

#[cfg(debug_assertions)]
mod modeled {
    use super::*;
    use std::sync::Mutex;

    #[derive(serde::Serialize, Clone)]
    pub(super) struct Observation {
        event: String,
        unix_ns: u64,
        outcome: &'static str,
    }

    #[derive(Default)]
    pub(super) struct State {
        pub foreground: AtomicBool,
        pub outcome: std::sync::atomic::AtomicU8,
        pub attempts: std::sync::atomic::AtomicUsize,
        pub completed: std::sync::atomic::AtomicUsize,
        pub hold_show: AtomicBool,
        pub activation_requested: AtomicBool,
        latest_token: Mutex<Option<Zeroizing<String>>>,
        pub records: Mutex<VecDeque<Observation>>,
    }

    impl State {
        pub fn activation(&self) -> Option<String> {
            if self.activation_requested.swap(false, Ordering::AcqRel) {
                self.latest_token
                    .lock()
                    .ok()?
                    .as_ref()
                    .map(|token| token.as_str().to_owned())
            } else {
                None
            }
        }

        pub fn show(
            &self,
            port: &NotificationWorkerPort,
            stop: &AtomicBool,
            grant: &NotificationDelivery,
        ) -> NotificationOutcome {
            if stop.load(Ordering::Acquire)
                || !port.can_show(grant, self.foreground.load(Ordering::Acquire))
            {
                return NotificationOutcome::Skipped;
            }
            self.attempts.fetch_add(1, Ordering::AcqRel);
            let until = Instant::now() + Duration::from_secs(25);
            while self.hold_show.load(Ordering::Acquire) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            let (outcome, label) = match self.outcome.load(Ordering::Acquire) {
                1 => (NotificationOutcome::Blocked, "blocked"),
                2 => (NotificationOutcome::Unknown, "unknown"),
                _ => {
                    if let Ok(mut latest) = self.latest_token.lock() {
                        *latest = Some(Zeroizing::new(grant.token.clone()));
                    }
                    (NotificationOutcome::Accepted, "accepted")
                }
            };
            if let Ok(mut records) = self.records.lock() {
                if records.len() >= 16 {
                    records.pop_front();
                }
                records.push_back(Observation {
                    event: kilo_hex(&grant.qualification_event()),
                    unix_ns: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .ok()
                        .and_then(|time| u64::try_from(time.as_nanos()).ok())
                        .unwrap_or_default(),
                    outcome: label,
                });
            }
            self.completed.fetch_add(1, Ordering::AcqRel);
            outcome
        }
    }
}
