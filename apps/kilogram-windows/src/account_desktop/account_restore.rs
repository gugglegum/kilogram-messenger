use super::*;
use kilogram_cli::account_recovery::{self, Files, KnownFiles, Plan, RestoreStatus, Secrets};
use std::{path::Path, thread::JoinHandle, time::Instant};

#[derive(Default)]
pub(super) struct Wizard {
    profile: Option<PathBuf>,
    pub open: bool,
    destination: String,
    package: String,
    witness: String,
    known: Vec<(String, String)>,
    words: SecretEntry,
    password: SecretEntry,
    plan: Option<Plan>,
    worker: Option<JoinHandle<Result<Completion, String>>>,
    status: Option<Notice>,
    restored: bool,
    fingerprints: Vec<[u8; 32]>,
    final_input: bool,
    kit_reminder: bool,
    lost: bool,
    newer: bool,
    replace: bool,
    words_match: Option<(String, bool)>,
}

enum Completion {
    Inspected(Plan),
    WordFingerprint(String),
    Restored { destination: PathBuf, status: RestoreStatus },
    EarlyDestinationRejected,
}

enum Notice {
    Message(String),
    EarlyDestination,
}

#[derive(Default)]
pub(super) struct SecretEntry {
    value: Zeroizing<String>,
    touched: Option<Instant>,
}

impl SecretEntry {
    pub(super) fn take(&mut self) -> Zeroizing<String> {
        self.touched = None;
        std::mem::take(&mut self.value)
    }

    fn clear(&mut self) {
        self.value.zeroize();
        self.touched = None;
    }

    pub(super) fn present(&mut self, ui: &mut egui::Ui, name: &str) -> egui::Response {
        if let Some(time) = self.touched {
            if let Some(remaining) = Duration::from_secs(120).checked_sub(time.elapsed()) {
                ui.ctx().request_repaint_after(remaining);
            } else {
                self.clear();
            }
        }
        // The widget stores only display/focus state. Secret input never
        // enters TextEdit, its undo history or accessible text selection.
        let label: String = if self.value.is_empty() {
            name.into()
        } else {
            format!("{name} {}", "•".repeat(self.value.chars().count().min(12)))
        };
        let response = ui
            .add(egui::Button::new(label).wrap())
            .on_hover_text("Введите вручную. Backspace удаляет последний символ.");
        if response.clicked() {
            response.request_focus();
        }
        if response.has_focus() {
            ui.input_mut(|input| {
                input.events.retain_mut(|event| {
                    match event {
                        egui::Event::Text(value)
                        | egui::Event::Ime(egui::ImeEvent::Commit(value)) => {
                            if self.value.len() + value.len() <= 4096
                                && !value.chars().any(char::is_control)
                            {
                                self.value.push_str(value);
                                self.touched = Some(Instant::now());
                            }
                            value.zeroize();
                        }
                        egui::Event::Key {
                            key: egui::Key::Backspace,
                            pressed: true,
                            ..
                        } => {
                            if let Some((last, _)) = self.value.char_indices().next_back() {
                                self.value = Zeroizing::new(self.value[..last].to_owned());
                            }
                            self.touched = Some(Instant::now());
                        }
                        egui::Event::Key {
                            key: egui::Key::A,
                            pressed: true,
                            modifiers,
                            ..
                        } if modifiers.command => {
                            self.clear();
                        }
                        egui::Event::Paste(value)
                        | egui::Event::Ime(egui::ImeEvent::Preedit(value)) => value.zeroize(),
                        egui::Event::Copy | egui::Event::Cut | egui::Event::Ime(_) => {}
                        _ => return true,
                    }
                    false
                })
            });
        }
        response
    }

    pub(super) fn accepted_password(&self) -> bool {
        self.value.len() >= 16
    }
    fn present_value(&self) -> bool {
        !self.value.is_empty()
    }
}

impl Wizard {
    pub(super) fn set_profile(&mut self, path: PathBuf) {
        self.kit_reminder = account_recovery::kit_refresh_needed(&path);
        self.destination = path.to_string_lossy().into_owned();
        self.profile = Some(path);
    }
    pub(super) fn busy(&self) -> bool {
        self.worker.is_some()
    }
    fn checked(&self) -> bool {
        self.plan
            .as_ref()
            .is_some_and(|p| p.verified_words && p.verified_metadata)
    }
    pub(super) fn sensitive(&self) -> bool {
        self.open && !self.restored && (!self.checked() || self.final_input)
    }
    pub(super) fn kit_reminder(&mut self, view: &AccountView) -> bool {
        if self.kit_reminder
            && view
                .scoped_recovery
                .as_ref()
                .is_some_and(|status| status.state == "verified")
        {
            self.kit_reminder = false;
        }
        self.kit_reminder
    }
    pub(super) fn clear_words(&mut self) {
        self.words.clear();
        self.password.clear();
        self.words_match = None;
    }

    fn files(&self) -> Files {
        Files {
            package: PathBuf::from(&self.package),
            witness: PathBuf::from(&self.witness),
            known: self
                .known
                .iter()
                .map(|(confirmation, package)| KnownFiles {
                    witness: PathBuf::from(confirmation),
                    package: (!package.trim().is_empty()).then(|| PathBuf::from(package)),
                })
                .collect(),
        }
    }

    fn changed(&mut self) {
        self.plan = None;
        self.status = None;
        self.replace = false;
        self.lost = false;
        self.newer = false;
        self.final_input = false;
        self.words.clear();
        self.password.clear();
    }
}

impl AccountDesktopApp {
    pub(super) fn welcome(&mut self, ctx: &egui::Context, view: &AccountView) {
        if self.account_restore.open {
            self.restore_panel(ctx);
            return;
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Добро пожаловать в Kilogram");
            ui.label(
                "Ваши сообщения хранятся на ваших устройствах. Один аккаунт для всех собеседников.",
            );
            let create = ui.add_enabled(
                !self.closing && !view.recovery_pending,
                egui::Button::new("Создать аккаунт"),
            );
            qualify_widget!(self, "create-account", create);
            if create.clicked()
                && let Some(handle) = &self.handle
                && let Err(error) = handle.create_account()
            {
                self.problem = Some(error.to_string());
            }
            let text = if view.recovery_pending {
                "Продолжить восстановление"
            } else {
                "Восстановить аккаунт"
            };
            let restore = ui.add_enabled(
                !self.closing && self.account_restore.profile.is_some(),
                egui::Button::new(text),
            );
            qualify_widget!(self, "account-restore-open", restore);
            if restore.clicked() {
                self.account_restore.open = true;
                self.help_open = false;
                ctx.request_repaint();
            }
        });
    }

    fn restore_panel(&mut self, ctx: &egui::Context) {
        #[derive(Clone, Copy)]
        enum Action {
            Inspect,
            Fingerprint,
            Confirm,
            Cancel,
            Close,
        }

        if self
            .account_restore
            .worker
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
        {
            let finished = self
                .account_restore
                .worker
                .take()
                .and_then(|worker| worker.join().ok());
            match finished {
                Some(Ok(Completion::Inspected(plan))) => {
                    self.account_restore.status = None;
                    self.account_restore.plan = Some(plan);
                    self.account_restore.lost = false;
                    self.account_restore.newer = false;
                    self.account_restore.replace = false;
                }
                Some(Ok(Completion::WordFingerprint(id))) => {
                    self.account_restore.status = Some(Notice::Message(format!("Отпечаток записанных слов: {id}")));
                }
                Some(Ok(Completion::Restored { destination, status })) => {
                    let (account, device, fingerprints) = match status {
                        RestoreStatus::Ready {
                            account,
                            device,
                            fingerprints,
                        }
                        | RestoreStatus::Readback {
                            account,
                            device,
                            fingerprints,
                        } => (account, device, fingerprints),
                    };
                    self.account_restore.restored = true;
                    self.account_restore.fingerprints = fingerprints;
                    self.account_restore.status = Some(Notice::Message(format!(
                        "Профиль готов. Папка: {}. Аккаунт {account}, новое устройство {device}.",
                        safe(&destination.to_string_lossy())
                    )));
                }
                Some(Ok(Completion::EarlyDestinationRejected)) => {
                    self.account_restore.status = Some(Notice::EarlyDestination);
                }
                Some(Err(message)) => self.account_restore.status = Some(Notice::Message(message)),
                None => {
                    self.account_restore.status = Some(Notice::Message(
                        "Результат не подтверждён. Повторите проверку тех же материалов.".into(),
                    ))
                }
            }
        }
        let mut action = None;
        egui::CentralPanel::default().show(ctx, |ui| {
            let _form = egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Восстановление аккаунта");
                if let Some(message) = &self.account_restore.status {
                    let response = ui.label(match message {
                        Notice::Message(text) => text.as_str(),
                        Notice::EarlyDestination => "Мастер не подготовил профиль в выбранной папке. Проверьте путь или выберите другую новую папку. Снова проверьте материалы и подтвердите решение.",
                    });
                    qualify_widget!(self, "account-restore-status", response);
                    if matches!(message, Notice::EarlyDestination) {
                        qualify_widget!(self, "account-restore-early-refusal", response);
                    }
                }
                if self.account_restore.restored {
                    ui.label("Закройте мастер и снова запустите Kilogram с этой папкой. Сохраните и проверьте новый комплект.");
                    if !self.account_restore.fingerprints.is_empty() {
                        ui.collapsing("Отпечатки прежних контекстов для сверки", |ui| {
                            ui.label("Связь с каждой прежней перепиской проверяется отдельно.");
                            for fingerprint in &self.account_restore.fingerprints {
                                ui.label(fingerprint.iter().map(|b| format!("{b:02x}")).collect::<String>());
                            }
                        });
                    }
                    let close = ui.button("Закрыть мастер");
                    qualify_widget!(self, "account-restore-close", close);
                    if close.clicked() { action = Some(Action::Close); }
                    return;
                }
                if self.account_restore.busy() {
                    ui.label("Проверяю материалы или заканчиваю запись профиля…");
                    ctx.request_repaint_after(Duration::from_millis(32));
                    return;
                }

                if self.account_restore.checked() {
                    if let Some(plan) = &self.account_restore.plan {
                        ui.label(format!("Папка нового профиля: {}", safe(&plan.target.to_string_lossy())));
                        if plan.changes_recovery_destination() {
                            ui.label("Подготовка в прежней папке не завершилась до записи профиля. Подтвердите продолжение в указанной новой папке с тем же удостоверением. Содержимое прежней папки сохранится.");
                        }
                    }
                    if !self.account_restore.final_input {
                        self.restore_decision(ui);
                    } else {
                        ui.label("Для замены ещё раз введите слова и пароль. Мастер очистил предыдущий ввод.");
                        let words = self.account_restore.words.present(ui, "24 английских слова");
                        qualify_widget!(self, "account-restore-words", words);
                        let password = self.account_restore.password.present(ui, "Пароль комплекта");
                        qualify_widget!(self, "account-restore-password", password);
                        let confirm = self.account_restore.lost && self.account_restore.newer && self.account_restore.replace
                            && self.account_restore.words.present_value() && self.account_restore.password.accepted_password();
                        let restore = ui.add_enabled(confirm && !self.closing, egui::Button::new("Заменить удостоверения и восстановить"));
                        qualify_widget!(self, "account-restore-confirm", restore);
                        if restore.clicked() { action = Some(Action::Confirm); }
                        if ui.button("Назад").clicked() {
                            self.account_restore.final_input = false;
                            self.account_restore.clear_words();
                        }
                    }
                    let cancel = ui.button("Отмена");
                    qualify_widget!(self, "account-restore-cancel", cancel);
                    if cancel.clicked() || ctx.input(|i| i.key_pressed(egui::Key::Escape)) { action = Some(Action::Cancel); }
                    return;
                }
                ui.label("Выберите комплект и соответствующее подтверждение из отдельного хранилища. Пароль открывает сведения об идентичностях. Переписка и файлы останутся только на прежних устройствах.");
                ui.label("Папка нового профиля");
                let destination = ui.add(egui::TextEdit::singleline(&mut self.account_restore.destination)
                    .hint_text("Полный путь к новой папке").char_limit(4096));
                qualify_widget!(self, "account-restore-target", destination);
                let mut changed = destination.changed();
                for (tag, label, value) in [
                    ("account-restore-package", "Полный путь к комплекту", &mut self.account_restore.package),
                    ("account-restore-witness", "Полный путь к подтверждению", &mut self.account_restore.witness),
                ] {
                    let response = ui.add(egui::TextEdit::singleline(value).hint_text(label).char_limit(4096));
                    changed |= response.changed();
                    qualify_widget!(self, tag, response);
                }
                let mut remove = None;
                for (index, (witness, package)) in self.account_restore.known.iter_mut().enumerate() {
                    ui.push_id(index, |ui| {
                        ui.label(format!("Известное подтверждение {}", index + 1));
                        let older_witness = ui.add(egui::TextEdit::singleline(witness).hint_text("Путь к известному подтверждению").char_limit(4096));
                        let older_package = ui.add(egui::TextEdit::singleline(package).hint_text("Путь к его комплекту, если сохранился").char_limit(4096));
                        changed |= older_witness.changed() || older_package.changed();
                        if ui.button("Убрать поле").clicked() { remove = Some(index); }
                    });
                }
                if let Some(index) = remove { self.account_restore.known.remove(index); changed = true; }
                if self.account_restore.known.len() < 4 && ui.button("Добавить известное подтверждение").clicked() {
                    self.account_restore.known.push(Default::default());
                    changed = true;
                }
                if changed { self.account_restore.changed(); }

                if let Some(plan) = &self.account_restore.plan {
                    ui.label(format!("Аккаунт {}. Ревизия полномочий {}. Номер комплекта {}.",
                        plan.account, plan.authority, plan.publication));
                    ui.label("Материалов пока недостаточно. Введите записанные слова и пароль, затем повторите проверку.");
                }
                let words = self.account_restore.words.present(ui, "24 английских слова");
                qualify_widget!(self, "account-restore-words", words);
                let password = self.account_restore.password.present(ui, "Пароль комплекта");
                qualify_widget!(self, "account-restore-password", password);
                let files = self.account_restore.files();
                let can_check = Path::new(&self.account_restore.destination).is_absolute()
                    && files.package.is_absolute() && files.witness.is_absolute()
                    && files.package != files.witness;
                let inspect = ui.add_enabled(can_check, egui::Button::new("Проверить материалы"));
                qualify_widget!(self, "account-restore-inspect", inspect);
                if inspect.clicked() { action = Some(Action::Inspect); }
                if !can_check && self.account_restore.words.present_value()
                    && ui.button("Проверить только записанные слова").clicked()
                {
                    action = Some(Action::Fingerprint);
                }
                let cancel = ui.button("Отмена");
                qualify_widget!(self, "account-restore-cancel", cancel);
                if cancel.clicked() || ctx.input(|i| i.key_pressed(egui::Key::Escape)) { action = Some(Action::Cancel); }
            });
            #[cfg(debug_assertions)]
            if self.qualification.is_some() {
                let viewport = ui.interact(_form.inner_rect, egui::Id::new("account-restore-viewport"), egui::Sense::hover());
                qualify_widget!(self, "account-restore-viewport", viewport);
            }
        });
        match action {
            Some(Action::Close) => self.initiate_close(),
            Some(Action::Cancel) => {
                self.account_restore.changed();
                self.account_restore.open = false;
                self.account_restore.lost = false;
                self.account_restore.newer = false;
            }
            Some(action) => {
                if self.account_restore.profile.is_none() {
                    return;
                }
                let profile = PathBuf::from(&self.account_restore.destination);
                let files = self.account_restore.files();
                let secrets = Secrets {
                    words: self.account_restore.words.take(),
                    password: self.account_restore.password.take(),
                };
                let plan = self.account_restore.plan.take();
                self.account_restore.final_input = false;
                let qualification = cfg!(debug_assertions) && {
                    #[cfg(debug_assertions)]
                    {
                        self.qualification.is_some()
                    }
                    #[cfg(not(debug_assertions))]
                    {
                        false
                    }
                };
                self.account_restore.status = None;
                self.account_restore.replace = false;
                let repaint = ctx.clone();
                match std::thread::Builder::new().name("kilogram-account-recovery".into()).spawn(move || {
                    let result = match action {
                        Action::Inspect => account_recovery::inspect(&profile, &files, &secrets, qualification).map(Completion::Inspected),
                        Action::Fingerprint => account_recovery::word_fingerprint(&secrets.words).map(Completion::WordFingerprint),
                        Action::Confirm => plan.as_ref().ok_or_else(|| anyhow::anyhow!("Проверьте материалы заново"))
                            .and_then(|plan| {
                                account_recovery::restore(plan, &files, &secrets, qualification)
                                    .map(|status| Completion::Restored { destination: plan.target.clone(), status })
                            }),
                        _ => unreachable!(),
                    };
                    let result = match result {
                        Err(error) if error.is::<account_recovery::EarlyDestinationError>() => Ok(Completion::EarlyDestinationRejected),
                        Err(error) if matches!(action, Action::Confirm) => Err(format!("Результат восстановления не подтверждён. Для проверки используйте те же материалы и папку. {}", safe(&error.to_string()))),
                        outcome => outcome.map_err(|error| safe(&error.to_string())),
                    };
                    repaint.request_repaint();
                    result
                }) {
                    Ok(worker) => self.account_restore.worker = Some(worker),
                    Err(_) => self.account_restore.status = Some(Notice::Message("Мастер временно недоступен".into())),
                }
            }
            None => {}
        }
    }

    fn restore_decision(&mut self, ui: &mut egui::Ui) {
        let Some(plan) = &self.account_restore.plan else {
            return;
        };
        ui.label(format!(
            "Аккаунт {}. Ревизия полномочий {}. Номер комплекта {}.",
            plan.account, plan.authority, plan.publication
        ));
        if let Some(catalogue) = &plan.catalogue {
            show_recovery_catalogue(ui, catalogue);
        } else {
            ui.label("В этом комплекте прежнего формата нет списка контактов и комнат.");
        }
        ui.label("Утраченная копия может по-прежнему хранить историю и работать со старыми контекстными контактами. Замена здесь не отключает её удалённо.");
        ui.label("Если устройство могло попасть к другому человеку, предупредите собеседников известным способом. Так они смогут остановить обмен со старым устройством до проверки смены.");
        ui.label("Если старое устройство доступно, проверьте на нём свежий комплект и закройте клиент. Мастер учитывает доступные подтверждения.");
        ui.label("Если для аккаунта известна обязательная процедура с несколькими подтверждающими устройствами, используйте её отдельно.");
        ui.collapsing(
            "Какие удостоверения будут заменены",
            |ui| {
                for device in &plan.replacing {
                    ui.label(device);
                }
            },
        );
        let closed = ui.checkbox(
            &mut self.account_restore.lost,
            "Старый профиль закрыт либо недоступен",
        );
        qualify_widget!(self, "account-restore-old-closed", closed);
        let known = ui.checkbox(&mut self.account_restore.newer, "Я учёл все известные подтверждения и проверил, что нет известного более нового или конфликтующего комплекта");
        qualify_widget!(self, "account-restore-known", known);
        let replace = ui.checkbox(
            &mut self.account_restore.replace,
            "Подтверждаю замену старых удостоверений одним новым устройством",
        );
        qualify_widget!(self, "account-restore-replace", replace);
        let next = ui.add_enabled(
            self.account_restore.lost && self.account_restore.newer && self.account_restore.replace,
            egui::Button::new("Продолжить"),
        );
        qualify_widget!(self, "account-restore-next", next);
        if next.clicked() {
            self.account_restore.final_input = true;
        }
    }

    pub(super) fn prepare_words(&mut self, ui: &mut egui::Ui, view: &AccountView) {
        ui.label("Переписка и файлы в комплект не входят. Сохраните записанные 24 английских слова, пароль и два файла. Подтверждение храните отдельно.");
        let entry = self
            .account_restore
            .words
            .present(ui, "Введите записанные 24 слова");
        qualify_widget!(self, "account-prepare-words", entry);
        let check = ui.add_enabled(
            self.account_restore.words.present_value() && view.account.is_some(),
            egui::Button::new("Проверить записанные слова"),
        );
        qualify_widget!(self, "account-prepare-check", check);
        if check.clicked()
            && let Some(account) = &view.account
        {
            let words = self.account_restore.words.take();
            self.account_restore.words_match = Some((
                account.clone(),
                account_recovery::words_match(&words, account),
            ));
        }
        if let Some((account, matched)) = &self.account_restore.words_match
            && view.account.as_ref() == Some(account)
        {
            let result = ui.label(if *matched {
                "Записанные слова соответствуют открытому аккаунту"
            } else {
                "Слова не соответствуют открытому аккаунту. Проверьте порядок и написание."
            });
            qualify_widget!(
                self,
                if *matched {
                    "account-prepare-match"
                } else {
                    "account-prepare-mismatch"
                },
                result
            );
        }
    }
}

pub(super) fn show_recovery_catalogue(
    ui: &mut egui::Ui,
    catalogue: &kilogram_cli::recovery_view::RecoveryPreview,
) {
    ui.heading("Прежние переписки");
    ui.small("Список из комплекта. Доступ и права проверяются отдельно.");
    for row in catalogue.contacts.iter().chain(&catalogue.rooms) {
        ui.label(safe(&row.label));
        if let Some(kind) = &row.kind {
            ui.small(kind);
        }
        ui.small(&row.status);
    }
}
