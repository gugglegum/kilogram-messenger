use super::*;
use kilogram_protocol::replies_v1::CapturedTarget;
use zeroize::Zeroizing;

mod attachments;

#[derive(Default)]
pub(super) struct GroupUi {
    pub selected: Option<String>,
    projection: Option<GroupsView>,
    title: Option<(String, bool, bool)>,
    buffers: BTreeMap<String, Zeroizing<String>>,
    reply_targets: BTreeMap<String, CapturedTarget>,
    draft_revisions: BTreeMap<String, u64>,
    dirty: BTreeMap<String, Option<DraftStamp>>,
    shown_draft: Option<DraftStamp>,
    gesture_draft: Option<DraftStamp>,
    confirmation: Option<(String, Vec<u8>, Option<String>)>,
    archive_confirmation: Option<(String, Vec<u8>, u64)>,
    shown: Option<PresentedGroup>,
    gesture: Option<PresentedGroup>,
    export: Option<attachments::SaveSelection>,
}

impl GroupUi {
    pub(super) fn notification_room(&self, id: [u8; 32]) -> Option<&GroupCard> {
        self.projection.as_ref()?.groups.iter().find(|room| {
            kilogram_runtime_ipc::ordered2::id(&room.id).ok() == Some(id)
        })
    }

    pub(super) fn reply_gesture(&self, shown: &PresentedGroup) -> Option<PresentedGroup> {
        self.gesture.clone()
            .filter(|target| target.card.id == shown.card.id && target.card.head == shown.card.head)
    }

    pub fn reply_head(&self) -> Option<kilogram_protocol::groups_v1::Head> {
        let selected = self.selected.as_ref()?;
        self.shown.as_ref().filter(|shown| &shown.card.id == selected).map(|shown| shown.card.head)
    }

    pub fn reply_target(&self, id: &str) -> Option<CapturedTarget> {
        self.reply_targets.get(id).copied()
    }

    pub fn reply_draft_version(&self, id: &str) -> (Option<DraftStamp>, u64) {
        (self.shown_draft, self.draft_revisions.get(id).copied().unwrap_or(0))
    }

    fn draft_changed(&mut self, id: &str) {
        let revision = self.draft_revisions.entry(id.to_owned()).or_default();
        *revision = revision.saturating_add(1);
        self.dirty.insert(id.to_owned(), None);
    }

    pub fn set_reply(&mut self, id: &str, target: Option<CapturedTarget>) {
        if self.reply_targets.get(id).copied() == target { return; }
        if let Some(target) = target {
            self.reply_targets.insert(id.to_owned(), target);
        } else {
            self.reply_targets.remove(id);
        }
        self.draft_changed(id);
    }

    pub(super) fn reading_uncovered(&self, frame: u64) -> bool {
        self.title.is_none()
            && self.confirmation.is_none()
            && self.archive_confirmation.is_none()
            && !self.export.as_ref().is_some_and(|save| save.prompt_visible(frame))
    }

    pub(super) fn reset_selection(&mut self) {
        self.selected = None;
        self.confirmation = None;
        self.archive_confirmation = None;
        self.shown = None;
        self.gesture = None;
        self.shown_draft = None;
        self.gesture_draft = None;
        self.export = None;
    }

    pub(super) fn freeze_gesture(&mut self, input: &egui::RawInput) {
        if input.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::PointerButton {
                    pressed: true,
                    button: egui::PointerButton::Primary,
                    ..
                } | egui::Event::Key {
                    pressed: true,
                    key: egui::Key::Enter | egui::Key::Space,
                    ..
                }
            )
        }) {
            self.gesture.clone_from(&self.shown);
            self.gesture_draft = self.shown_draft;
        }
    }

    pub(super) fn has_dirty_drafts(&mut self, view: Option<&AccountView>) -> bool {
        let drafts = view
            .and_then(|view| view.composers.as_ref())
            .filter(|snapshot| snapshot.available);
        self.dirty.retain(|id, pending| {
            !pending.is_some_and(|expected| {
                drafts.is_some_and(|snapshot| {
                    snapshot
                        .groups
                        .iter()
                        .any(|slot| slot.group == *id && draft_acknowledged(slot.stamp, expected))
                })
            })
        });
        !self.dirty.is_empty()
    }
}

fn draft_acknowledged(actual: DraftStamp, expected: DraftStamp) -> bool {
    actual.slot == expected.slot
        && actual.store == expected.store
        && actual.revision >= expected.revision
}

pub(super) fn member_label(view: &AccountView, peer: &GroupIdentity) -> String {
    let label = if view.account.as_ref() == Some(&peer.account) {
        "Вы"
    } else {
        view.contacts
            .iter()
            .find(|contact| contact.peer_account.as_ref() == Some(&peer.account))
            .map_or("Участник", |contact| contact.label.as_str())
    };
    format!("{} · {}", safe(label), peer.device)
}

fn phase_label(phase: GroupPhase) -> &'static str {
    match phase {
        GroupPhase::Invited => "Приглашение",
        GroupPhase::Joining => "Вступление ожидает подтверждения",
        GroupPhase::Active => "В группе",
        GroupPhase::Left => "Вы вышли из группы",
        GroupPhase::Removed => "Устройство исключено",
        GroupPhase::Closed => "Группа закрыта",
        GroupPhase::Conflict => "Состав группы расходится",
        GroupPhase::Retiring => "Удаление архива начато",
    }
}

impl AccountDesktopApp {
    fn group_projection(&mut self) -> Option<GroupsView> {
        if let Some(view) = self.handle.as_ref().and_then(AppHandle::groups) {
            self.groups
                .buffers
                .retain(|id, _| view.groups.iter().any(|card| &card.id == id));
            self.groups
                .dirty
                .retain(|id, _| view.groups.iter().any(|card| &card.id == id));
            if self
                .groups
                .selected
                .as_ref()
                .is_some_and(|id| !view.groups.iter().any(|card| &card.id == id))
            {
                self.groups.reset_selection();
            }
            self.groups.projection = Some(view);
        }
        self.groups.projection.clone()
    }

    pub(super) fn group_creation(&mut self, ui: &mut egui::Ui) {
        let Some(groups) = self.group_projection().filter(|groups| groups.supported) else {
            return;
        };
        let add = ui.add_enabled(
            !self.closing && !self.close_prompt,
            egui::Button::new("Новая группа"),
        );
        qualify_widget!(self, "group-new", add);
        if add.clicked() {
            ui.close();
            self.groups.title = Some((String::new(), false, false));
            self.add_open = false;
        }
        if groups.channels {
            let add = ui.add_enabled(
                !self.closing && !self.close_prompt,
                egui::Button::new("Новый закрытый канал"),
            );
            qualify_widget!(self, "channel-new", add);
            if add.clicked() {
                ui.close();
                self.groups.title = Some((String::new(), true, false));
                self.add_open = false;
            }
        }
        if groups.scoped {
            for (channel, label) in [(false, "Новая контекстная группа"), (true, "Новый контекстный канал")] {
                if channel && !groups.channels { continue; }
                let create = ui.add_enabled(!self.closing && !self.close_prompt, egui::Button::new(label));
                qualify_widget!(self, if channel { "scoped-channel-new" } else { "scoped-group-new" }, create);
                if create.clicked() {
                    ui.close();
                    self.groups.title = Some((String::new(), channel, true));
                    self.add_open = false;
                }
            }
        }
    }

    pub(super) fn group_sidebar(&mut self, ui: &mut egui::Ui) {
        let Some(groups) = self.group_projection().filter(|groups| groups.supported) else {
            return;
        };
        for (channel, heading) in [(false, "Группы"), (true, "Каналы")] {
            let mut cards = groups.groups.iter()
                .filter(|card| card.channel_audience.is_some() == channel)
                .peekable();
            if cards.peek().is_some() {
                workspace::section(ui, heading);
            }
            for card in cards {
                let width = ui.available_width();
                let badge = kilogram_runtime_ipc::ordered2::id(&card.id).ok().map_or_else(String::new, |id|
                    self.reading.badge([ReadingTarget::Room(id)]));
                let title = if badge.is_empty() { safe(&card.title) } else { format!("{}  · {badge}", safe(&card.title)) };
                let open = ui.add_enabled(
                    !self.closing && !self.close_prompt,
                    workspace::navigation_row(
                        &title, self.groups.selected.as_ref() == Some(&card.id), width),
                );
                qualify_widget!(self, format!("group-open:{}", card.id), open);
                if open.clicked()
                    && let Some(handle) = &self.handle
                {
                    match handle.choose_group(&card.id) {
                        Ok(()) => {
                            self.advance_navigation();
                            self.groups.reset_selection();
                            self.groups.selected = Some(card.id.clone());
                            self.active = None;
                            self.target = None;
                            self.gesture_target = None;
                            self.decision = None;
                            self.gesture_decision = None;
                            self.decision_open = false;
                            self.ime.clear();
                        }
                        Err(error) => self.problem = Some(error.to_string()),
                    }
                }
                if card.phase != GroupPhase::Active {
                    ui.small(phase_label(card.phase));
                }
            }
        }
    }

    pub(super) fn group_create_window(&mut self, ctx: &egui::Context) {
        let Some((mut title, channel, scoped)) = self.groups.title.take() else {
            return;
        };
        let mut keep = true;
        let heading = match (channel, scoped) {
            (true, true) => "Новый контекстный канал",
            (true, false) => "Новый закрытый канал",
            (false, true) => "Новая контекстная группа",
            (false, false) => "Новая группа",
        };
        egui::Window::new(heading)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                let input =
                    ui.add(egui::TextEdit::singleline(&mut title)
                        .hint_text(if channel { "Название канала" } else { "Название группы" }));
                qualify_widget!(self, "group-title", input);
                let create = ui.add_enabled(
                    !title.trim().is_empty() && !self.closing,
                    egui::Button::new("Создать"),
                );
                qualify_widget!(self, "group-create", create);
                if create.clicked()
                    && let Some(handle) = &self.handle
                {
                    let name = title.trim().to_owned();
                    let result = if scoped {
                        handle.create_scoped_room(name, channel)
                    } else if channel {
                        handle.create_channel(name)
                    } else {
                        handle.create_group(name)
                    };
                    match result {
                        Ok(()) => keep = false,
                        Err(error) => self.problem = Some(error.to_string()),
                    }
                }
                if ui.button("Отмена").clicked() {
                    keep = false;
                }
            });
        if keep {
            self.groups.title = Some((title, channel, scoped));
        }
    }

    pub(super) fn group_chat(&mut self, ctx: &egui::Context, view: &AccountView) {
        self.groups.has_dirty_drafts(Some(view));
        let Some(id) = self.groups.selected.clone() else {
            return;
        };
        let groups = self.group_projection();
        let current = self
            .handle
            .as_ref()
            .and_then(|handle| handle.present_group(&id, self.frame).ok());
        if let Some(shown) = &current {
            self.groups.reconcile_export(&shown.card.id, shown.card.head.id, &shown.card.exports);
            self.groups.shown = current.clone();
        }
        // Keep drawing during a contended read. The action still needs the
        // current AppHandle selection and Owner epoch.
        let shown = current.or_else(|| self.groups.shown.clone().filter(|old| old.card.id == id));
        egui::CentralPanel::default().show(ctx, |ui| {
            let (Some(groups), Some(shown)) = (groups, shown) else {
                ui.label("Читаю группу…");
                return;
            };
            let card = &shown.card;
            let channel = card.channel_audience.is_some();
            let kind = if channel { "Закрытый канал" } else { "Группа" };
            let status = if channel {
                match card.phase {
                    GroupPhase::Active if card.is_creator => "Издатель",
                    GroupPhase::Active => "Только чтение",
                    GroupPhase::Joining => "Подписка ожидает подтверждения",
                    GroupPhase::Left => "Вы отписались",
                    GroupPhase::Closed => "Канал закрыт",
                    _ => phase_label(card.phase),
                }
            } else {
                phase_label(card.phase)
            };
            let (phase, details_button, search_button, files_button) =
                workspace::header(ui, &safe(&card.title), kind, status, self.details_open);
            qualify_widget!(self, "group-phase", phase);
            qualify_widget!(self, "conversation-details", details_button);
            if details_button.clicked() {
                self.details_open = !self.details_open;
            }
            self.search_header(ui, search_button);
            self.conversation_files_header(ui, files_button);
            if card.recovery_gap {
                let gap = ui.label("Некоторые публикации перед восстановлением могли не дойти.");
                qualify_widget!(self, "room-recovery-gap", gap);
            }
            if card.channel_expired > 0 {
                ui.label(format!("Пропущено публикаций по сроку доставки · {}", card.channel_expired));
            }
            if card.channel_window_exhausted {
                ui.label("Часть публикаций больше недоступна. Чтобы получать новые, отпишитесь и попросите новое приглашение.");
            }
            if card.waiting > 0 {
                ui.label(if card.phase == GroupPhase::Active {
                    "Часть истории ждёт предыдущие сообщения"
                } else {
                    "Часть истории осталась неполной"
                });
            }
            if card.waiting_revisions > 0 {
                ui.small(format!("Редакции ожидают исходную версию · {}", card.waiting_revisions));
            }
            if card.unavailable_revisions > 0 {
                ui.small(format!("Редакции сохранены отдельно. Исходная версия недоступна · {}", card.unavailable_revisions));
            }
            if let Some(notice) = groups.notice {
                let response = ui.label(safe(&notice));
                qualify_widget!(self, "group-notice", response);
            }
            let enabled = !self.closing && !self.close_prompt && !self.add_open
                && self.groups.title.is_none() && !self.decision_open;
            if !self.details_open {
                self.group_pending(ui, view, &shown, enabled);
            }
            let mut details = self.details_open;
            let close_details = workspace::details(ui.ctx(), &safe(&card.title), &mut details, |ui| {
                let role = if channel { "Издатель" } else { "Создатель" };
                ui.small(format!("{role} {}", member_label(view, &card.creator)));
                self.group_pending(ui, view, &shown, enabled);
                self.group_roster(ui, view, &shown, enabled);
                self.group_archive_button(ui, view, &shown, enabled);
            });
            if let Some(close) = close_details {
                qualify_widget!(self, "conversation-details-close", close);
            }
            self.details_open = details;
            if self.conversation_files_panel(ui) {
                return;
            }
            if self.room_reply_overlay(ui, view, &shown, enabled) {
                self.last_editor = None;
                return;
            }
            let reply_actions = self.reply_actions_allowed();
            let reply_capture = reply_actions && card.phase == GroupPhase::Active && (!channel || card.is_creator);
            if card.phase == GroupPhase::Active && (!channel || card.is_creator) {
                workspace::composer(ui, &id, |ui| self.group_editor(ui, view, &shown, enabled));
            }
            if !card.imports.is_empty() || !card.exports.is_empty() || card.file_import_notice.is_some() {
                workspace::auxiliary(ui, ("room-file-activity", &id), |ui| {
                    self.group_file_operations(ui, view, &shown, enabled);
                });
            }
            workspace::auxiliary(ui, ("room-draft-activity", &id), |ui| {
                self.group_draft_recovery(ui, view, &shown, enabled);
            });
            let revision_target = RevisionSelection::Group(shown.clone());
            let mut revision_offer = None;
            self.reading_controls(ui);
            self.search_panel(ui);
            self.reload_room_reading_position(card);
            self.refresh_parked_room(card);
            if self.search.results_shown() {
                self.revision_editor(ui.ctx(), view, &revision_target, None);
                return;
            }
            let preview = match self.search.daily_page() {
                Some(kilogram_cli::peer_app::ReadingPage::Room(page)) if page.id == id && page.head == card.head =>
                    Some(page.clone()),
                _ => None,
            };
            let search_serial = self.search.preview().map(|preview| preview.serial);
            let scroll_id = search_serial.map_or_else(|| id.clone(), |serial| format!("search-{id}-{serial}"));
            let parked = self.reading.room.clone().filter(|page| page.id == id && page.head == card.head);
            if let Some(page) = preview.or_else(|| search_serial.is_none().then(|| parked.or_else(||
                groups.page.filter(|page| page.id == id && page.head == card.head))).flatten())
            {
                if search_serial.is_none() {
                ui.horizontal(|ui| {
                    if let Some(cursor) = &page.older {
                        let button = ui.add_enabled(enabled && !self.reading.busy(), egui::Button::new("Раньше"));
                        if button.clicked() { self.reading.normal_history(); self.submit_group(&shown, GroupAction::Older(cursor.clone())); }
                    }
                    if ui.add_enabled(!self.reading.busy(), egui::Button::new("Последние")).clicked() { self.reading.normal_history(); self.submit_group(&shown, GroupAction::Latest); }
                });
                }
                let out = history_scroller(&scroll_id, ui.available_height(), search_serial.is_none()
                    && self.reading.stick_to_end(page.newer.is_none())).show(ui, |ui| {
                        for row in &page.rows {
                            workspace::group_bubble(ui, row.origin, |ui| {
                                let author = if row.origin == GroupHistoryOrigin::Own {
                                    "Вы".to_owned()
                                } else if row.origin == GroupHistoryOrigin::Unknown {
                                    "Автор не установлен".to_owned()
                                } else if channel && row.author == card.creator.device {
                                    "Издатель".to_owned()
                                } else if let Some(contact) = card.members.iter().find(|member| member.peer.device == row.author).and_then(|member| view.contacts.iter()
                                    .find(|contact| contact.peer_account.as_ref() == Some(&member.peer.account))) {
                                    safe(&contact.label)
                                } else {
                                    let prefix: String = row.author.chars().take(8).collect();
                                    format!("Участник · {prefix}")
                                };
                                ui.add(egui::Label::new(egui::RichText::new(author).small().strong()).truncate())
                                    .on_hover_text(&row.author);
                                if row.reply {
                                    self.replies.chip(ui, &row.id, self.handle.as_ref(), &self.reading, reply_actions,
                                        #[cfg(debug_assertions)] &mut self.qualification);
                                }
                                let text = revisions::visible_text(&row.text, row.version.as_ref());
                                if let Some(file) = &row.file {
                                    self.group_file_row(ui, view, &shown, &row.id, file, enabled, row.reading_point);
                                } else {
                                    if revision_offer.is_none() {
                                        revision_offer = self.revisions.shown_offer(&row.id, row.edit.as_ref(), text);
                                    }
                                    let response = history_message(ui, text);
                                    let response = self.search.highlight(ui, response, row.reading_point);
                                    self.reading.visible(ui, &response, row.reading_point);
                                    qualify_widget!(self, format!("group-row:{}", row.id), response);
                                    #[cfg(debug_assertions)]
                                    if let Some(q) = &mut self.qualification {
                                        q.message_text(ui, text, &row.id, &response);
                                    }
                                }
                                if enabled && let Some(action) = revisions::row_actions(
                                        ui, egui::Id::new((&id, self.navigation_epoch, card.head.id)),
                                        &row.id, text, row.version.as_ref(), row.edit.as_ref(),
                                        replies::version(&row.id, row.file.is_some(), row.version.as_ref(), reply_capture && !row.waiting),
                                        if row.waiting { None } else if let Some(file) = &row.file {
                                            forwarding::room_file_selection(file)
                                        } else { forwarding::text_selection(row.version.as_ref()) },
                                        #[cfg(debug_assertions)] &mut self.qualification,
                                    ) {
                                        let room = if channel { "Канал" } else { "Группа" };
                                        let audience = card.members.iter().filter(|member| !member.local)
                                            .map(|member| member_label(view, &member.peer)).collect::<Vec<_>>().join(", ");
                                        if let Some(gesture) = self.groups.gesture.clone()
                                            && gesture.card.id == card.id && gesture.card.head == card.head
                                        {
                                            self.revision_row(&RevisionSelection::Group(gesture), action,
                                                &format!("{room} · {}", card.title),
                                                &format!("Получатели текущего состава · {audience}"));
                                        }
                                }
                                reactions::show(ui, self.handle.as_ref(), &self.reading, &mut self.reactions,
                                    reactions::surface(self.navigation_epoch, self.search.preview().map(|preview| preview.serial), None),
                                    &row.id, replies::version(&row.id, row.file.is_some(), row.version.as_ref(), !row.waiting),
                                    enabled && reply_actions, #[cfg(debug_assertions)] &mut self.qualification);
                                if row.waiting { ui.small("Ждём предыдущие сообщения"); }
                                for delivery in &row.delivery {
                                    let status = match delivery.state {
                                        kilogram_cli::peer_app::GroupDeliveryState::Queued => "В очереди",
                                        kilogram_cli::peer_app::GroupDeliveryState::AwaitingParent => "Ждём предыдущие сообщения",
                                        kilogram_cli::peer_app::GroupDeliveryState::Stored => "Доставлено",
                                        kilogram_cli::peer_app::GroupDeliveryState::Unknown => "Доставка не подтверждена",
                                        kilogram_cli::peer_app::GroupDeliveryState::EpochChanged => "Состав изменился до доставки",
                                        kilogram_cli::peer_app::GroupDeliveryState::Expired => "Срок доставки истёк",
                                    };
                                    ui.small(format!("{} · {status}", member_label(view, &delivery.peer)));
                                }
                            });
                        }
                    });
                if search_serial.is_none() {
                    self.reading.room_scroll(&out, &page);
                }
            }
            self.revision_editor(ui.ctx(), view, &revision_target, revision_offer.as_ref());
        });
    }

    fn group_archive_button(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        shown: &PresentedGroup,
        enabled: bool,
    ) {
        let card = &shown.card;
        if !matches!(
            card.phase,
            GroupPhase::Removed | GroupPhase::Closed | GroupPhase::Retiring
        ) {
            return;
        }
        let draft_ready = view.composers.as_ref().is_some_and(|snapshot| {
            snapshot.available
                && snapshot
                    .groups
                    .iter()
                    .find(|slot| slot.group == card.id)
                    .is_none_or(|slot| slot.pending.is_none())
        });
        let enabled =
            enabled && card.can_archive && draft_ready && !self.groups.dirty.contains_key(&card.id);
        if !card.can_archive || !draft_ready {
            ui.small("Сначала проверьте неподтверждённые операции группы.");
        }
        let choice = (card.id.clone(), card.head.id.to_vec(), card.revision);
        if self.groups.archive_confirmation.as_ref() == Some(&choice) {
            ui.label("Удалить местную историю и черновик этой группы?");
            ui.horizontal(|ui| {
                let confirm =
                    ui.add_enabled(enabled, egui::Button::new("Удалить историю и черновик"));
                qualify_widget!(self, "group-archive-confirm", confirm);
                if confirm.clicked() {
                    self.submit_group(shown, GroupAction::Archive);
                    self.groups.archive_confirmation = None;
                }
                if ui.button("Отмена").clicked() {
                    self.groups.archive_confirmation = None;
                }
            });
        } else {
            let label = if card.phase == GroupPhase::Retiring {
                "Продолжить удаление архива"
            } else {
                "Удалить местный архив"
            };
            let archive = ui.add_enabled(enabled, egui::Button::new(label));
            qualify_widget!(self, "group-archive", archive);
            if archive.clicked() {
                self.groups.archive_confirmation = Some(choice);
            }
        }
    }

    fn group_pending(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        shown: &PresentedGroup,
        enabled: bool,
    ) {
        let card = &shown.card;
        let channel = card.channel_audience.is_some();
        if let Some(invitation) = &card.invitation {
            if card.phase == GroupPhase::Invited {
                ui.label(if channel { "Издатель и состав при подписке" } else { "Состав при вступлении" });
                for peer in &invitation.audience {
                    ui.small(member_label(view, peer));
                }
                ui.horizontal(|ui| {
                    let join = ui.add_enabled(enabled, egui::Button::new(if channel { "Подписаться" } else { "Вступить" }));
                    qualify_widget!(self, "group-accept", join);
                    if join.clicked() {
                        self.submit_group(shown, GroupAction::Join { accept: true });
                    }
                    let decline = ui.add_enabled(enabled, egui::Button::new("Отклонить"));
                    qualify_widget!(self, "group-decline", decline);
                    if decline.clicked() {
                        self.submit_group(shown, GroupAction::Join { accept: false });
                    }
                });
            } else if card.phase == GroupPhase::Active {
                ui.label(format!(
                    "Ждём участника · {}",
                    member_label(view, &invitation.target)
                ));
                if let Some(candidate) = &card.scoped_candidate {
                    let confirm = ui.add_enabled(enabled, egui::Button::new("Подтвердить участника"));
                    qualify_widget!(self, "scoped-room-confirm-candidate", confirm);
                    if confirm.clicked() {
                        self.submit_group(shown, GroupAction::AcceptScopedCandidate(candidate.clone()));
                    }
                }
            }
        }
        if card.members.is_empty() {
            return;
        }
        if let Some(binding) = &card.scoped_binding
            && let Some(contact) = view.contacts.iter().find(|contact| contact.relationship == binding.relationship)
        {
            ui.label(format!("{} предлагает связать личный чат с участником {}", safe(&contact.label), member_label(view, &binding.member)));
            ui.small("Собеседник узнает соответствие этих двух удостоверений.");
            let confirm = ui.add_enabled(enabled, egui::Button::new("Подтвердить связь"));
            qualify_widget!(self, "scoped-room-confirm-binding", confirm);
            if confirm.clicked() {
                self.submit_group(shown, GroupAction::ConfirmScopedBinding(binding.request.clone()));
            }
        }
    }

    fn group_roster(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        shown: &PresentedGroup,
        enabled: bool,
    ) {
        let card = &shown.card;
        if card.members.is_empty() {
            return;
        }
        let channel = card.channel_audience.is_some();
        let members = ui.collapsing("Участники", |ui| {
            for member in &card.members {
                ui.horizontal_wrapped(|ui| {
                    ui.small(member_label(view, &member.peer));
                    match member.route {
                        GroupRoute::Waiting => {
                            ui.small("Ждём разрешённого соединения");
                        }
                        GroupRoute::Unsupported => {
                            ui.small(if channel { "Версия собеседника не поддерживает каналы" }
                                else { "Версия собеседника не поддерживает группы" });
                        }
                        GroupRoute::MissingContact => {
                            ui.small("Нужен подтверждённый контакт");
                        }
                        GroupRoute::ChainUnavailable => {
                            ui.small("Цепочка составов недоступна. Может потребоваться новое вступление.");
                        }
                        GroupRoute::Local | GroupRoute::Ready | GroupRoute::ChannelRoster => (),
                    }
                    if card.is_creator && card.phase == GroupPhase::Active && !member.local {
                        let remove = ui.add_enabled(enabled, egui::Button::new("Удалить"));
                        qualify_widget!(self, format!("group-remove:{}", member.id), remove);
                        if remove.clicked() {
                            self.groups.confirmation = Some((
                                card.id.clone(),
                                card.head.id.to_vec(),
                                Some(member.id.clone()),
                            ));
                        }
                    }
                });
                if card.scoped && card.phase == GroupPhase::Active
                    && matches!(member.route, GroupRoute::MissingContact | GroupRoute::Waiting)
                    && (!channel || card.is_creator || member.peer == card.creator)
                {
                    let link = ui.collapsing(format!("Связь с участником {}", member_label(view, &member.peer)), |ui| {
                        ui.small("Выбранный собеседник узнает удостоверение, которым вы пользуетесь в этой комнате.");
                        for contact in view.contacts.iter().filter(|contact| contact.active && contact.approved) {
                            let Some(context) = contact.conversations.iter().find(|context| context.scoped && !context.previous) else { continue; };
                            let send = ui.add_enabled(enabled, egui::Button::new(format!("Предложить · {}", safe(&contact.label))));
                            qualify_widget!(self, format!("scoped-room-bind:{}:{}", member.id, contact.relationship), send);
                            if send.clicked() {
                                self.submit_group(shown, GroupAction::ProposeScopedBinding {
                                    member: member.id.clone(), target: context.choice.clone(),
                                });
                            }
                        }
                    });
                    qualify_widget!(self, format!("scoped-room-bind-list:{}", member.id), link.header_response);
                }
            }
        });
        qualify_widget!(self, "group-member-list", members.header_response);
        if card.phase != GroupPhase::Active {
            return;
        }
        if card.is_creator && card.invitation.is_none() && card.members.len() < 4 {
            let invites = ui.collapsing("Пригласить собеседника", |ui| {
                ui.small(if channel { "Публикации получат действующие подписчики и выбранный собеседник." }
                    else { "Каждый участник должен иметь подтверждённый контакт с остальными." });
                if channel {
                    for member in &card.members {
                        ui.small(member_label(view, &member.peer));
                    }
                }
                for contact in &view.contacts {
                    if !contact.active
                        || !contact.approved
                        || card.members.iter().any(|member| {
                            contact.peer_account.as_ref() == Some(&member.peer.account)
                        })
                    {
                        continue;
                    }
                    if let Some(context) = contact.conversations.iter()
                        .find(|context| context.scoped == card.scoped && (!context.scoped || !context.previous))
                    {
                        let invite =
                            ui.add_enabled(enabled, egui::Button::new(safe(&contact.label)));
                        qualify_widget!(
                            self,
                            format!("group-invite:{}", contact.relationship),
                            invite
                        );
                        if invite.clicked() {
                            self.submit_group(shown, GroupAction::Invite(context.choice.clone()));
                        }
                    }
                }
            });
            qualify_widget!(self, "group-invite-list", invites.header_response);
        }
        let leave = ui.add_enabled(
            enabled,
            egui::Button::new(match (channel, card.is_creator) {
                (true, true) => "Закрыть канал",
                (true, false) => "Отписаться",
                (false, true) => "Закрыть группу",
                (false, false) => "Покинуть группу",
            }),
        );
        qualify_widget!(self, "group-leave", leave);
        if leave.clicked() {
            self.groups.confirmation = Some((card.id.clone(), card.head.id.to_vec(), None));
        }
        if let Some((id, head, member)) = self.groups.confirmation.clone() {
            if id != card.id || head != card.head.id {
                self.groups.confirmation = None;
            } else {
                ui.horizontal_wrapped(|ui| {
                    let label = if let Some(member) = member
                        .as_ref()
                        .and_then(|id| card.members.iter().find(|entry| &entry.id == id))
                    {
                        format!("Удалить {}?", member_label(view, &member.peer))
                    } else if card.is_creator {
                        "Закрыть группу для всех?".into()
                    } else {
                        "Выйти из группы?".into()
                    };
                    ui.label(label);
                    let confirm = ui.add_enabled(enabled, egui::Button::new("Подтвердить"));
                    qualify_widget!(self, "group-confirm", confirm);
                    if confirm.clicked() {
                        self.groups.confirmation = None;
                        self.submit_group(
                            shown,
                            member.map_or(GroupAction::Leave, GroupAction::Remove),
                        );
                    }
                    if ui.button("Отмена").clicked() {
                        self.groups.confirmation = None;
                    }
                });
            }
        }
    }

    fn group_editor(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        shown: &PresentedGroup,
        enabled: bool,
    ) {
        let id = &shown.card.id;
        let channel = shown.card.channel_audience.is_some();
        let snapshot = view
            .composers
            .as_ref()
            .filter(|snapshot| snapshot.available);
        let draft =
            snapshot.and_then(|snapshot| snapshot.groups.iter().find(|slot| &slot.group == id));
        if !self.groups.dirty.contains_key(id) {
            if let Some(target) = draft.and_then(|draft| draft.reply) {
                self.groups.reply_targets.insert(id.clone(), target);
            } else if draft.is_some() {
                self.groups.reply_targets.remove(id);
            }
        }
        if let Some(target) = self.groups.reply_targets.get(id).copied() {
            let cancel = self.replies.composer(ui, target, enabled && snapshot.is_some());
            qualify_widget!(self, "reply-cancel", cancel);
            if cancel.clicked() { self.groups.set_reply(id, None); }
        }
        let buffer = self.groups.buffers.entry(id.clone()).or_default();
        if let Some(draft) = draft {
            if !self.groups.dirty.contains_key(id) && draft.text.as_str() != buffer.as_str() {
                buffer.zeroize();
                buffer.push_str(&draft.text);
            }
        }
        let editor = egui::ScrollArea::vertical()
            .id_salt(("group-editor-viewport", id))
            .max_height(90.0)
            .show(ui, |ui| {
                ui.add_enabled(
                    enabled && snapshot.is_some(),
                    egui::TextEdit::multiline(&mut **buffer)
                        .id_salt(("group-editor", id))
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .hint_text(if channel { "Публикация канала" } else { "Сообщение группе" }),
                )
            }).inner;
        qualify_widget!(self, "group-editor", editor);
        let body = buffer.clone();
        if editor.changed() { self.groups.draft_changed(id); }
        if self.groups.dirty.get(id) == Some(&None)
            && let Some(handle) = &self.handle
        {
            match handle.save_group_draft_value(shown, body.clone(), self.groups.reply_targets.get(id).copied()) {
                Ok(stamp) => {
                    self.groups.dirty.insert(id.clone(), Some(stamp));
                }
                Err(error) if editor.changed() => self.problem = Some(error.to_string()),
                Err(_) => (),
            }
            ui.ctx().request_repaint_after(Duration::from_millis(150));
        }
        let draft_status = if snapshot.is_none() {
            "Хранилище групповых черновиков недоступно"
        } else if self.groups.dirty.contains_key(id) {
            "Сохраняю черновик…"
        } else {
            "Черновик сохранён на этом устройстве"
        };
        let status = ui.small(draft_status);
        qualify_widget!(self, "group-draft-status", status);
        let stamp = self
            .groups
            .dirty
            .get(id)
            .copied()
            .unwrap_or_else(|| draft.map(|slot| slot.stamp));
        self.groups.shown_draft = stamp;
        let has_text = !body.trim().is_empty();
        let reply_size_ok = !self.groups.reply_targets.contains_key(id)
            || body.len() <= kilogram_protocol::replies_v1::MAX_TEXT;
        if !reply_size_ok { ui.small("Текст с ответом превышает 3840 байт. Сократите его или уберите ссылку."); }
        let message = ui.horizontal_wrapped(|ui| {
            let message = ui.add_enabled(
                enabled
                    && snapshot.is_some()
                    && draft.is_none_or(|slot| slot.pending.is_none())
                    && stamp.is_some()
                    && has_text
                    && reply_size_ok
                    && shown.card.members.len() > 1,
                egui::Button::new(if channel { "Опубликовать" } else { "Отправить" }),
            );
            qualify_widget!(self, "group-send", message);
            self.group_attachment_button(ui, shown, enabled);
            message
        }).inner;
        if message.clicked()
            && let Some(stamp) = self.groups.gesture_draft
        {
            self.submit_group(shown, GroupAction::Send(stamp));
        }
    }

    fn group_draft_recovery(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        shown: &PresentedGroup,
        enabled: bool,
    ) {
        let pending = view
            .composers
            .as_ref()
            .filter(|snapshot| snapshot.available)
            .and_then(|snapshot| {
                snapshot
                    .groups
                    .iter()
                    .find(|slot| slot.group == shown.card.id)
            })
            .and_then(|slot| slot.pending.as_ref());
        if let Some(pending) = pending {
            ui.label("Проверка исходной отправки");
            let check = ui.add_enabled(enabled, egui::Button::new("Проверить отправку"));
            qualify_widget!(self, "group-send-check", check);
            if check.clicked() {
                self.submit_group(shown, GroupAction::CheckSend);
            }
            if shown.card.phase == GroupPhase::Active
                && pending.head == shown.card.head
                && ui
                    .add_enabled(enabled, egui::Button::new("Повторить исходную отправку"))
                    .clicked()
            {
                self.submit_group(shown, GroupAction::ResumeSend);
            }
            let keep = ui.add_enabled(
                enabled,
                egui::Button::new("Сохранить текст для отдельной отправки"),
            );
            qualify_widget!(self, "group-send-keep", keep);
            if keep.clicked() {
                self.submit_group(shown, GroupAction::KeepDraft);
            }
        }
    }

    fn submit_group(&mut self, shown: &PresentedGroup, action: GroupAction) {
        self.enqueue_group(shown, action);
    }

    fn enqueue_group(&mut self, shown: &PresentedGroup, action: GroupAction) -> bool {
        if self.input_consumed {
            return false;
        }
        let Some(gesture) = &self.groups.gesture else {
            return false;
        };
        if gesture.card.id != shown.card.id || gesture.card.head != shown.card.head {
            return false;
        }
        self.input_consumed = true;
        let Some(handle) = &self.handle else {
            return false;
        };
        match handle.group_action(gesture, action) {
            Ok(()) => true,
            Err(error) => {
                self.problem = Some(error.to_string());
                false
            }
        }
    }
}
