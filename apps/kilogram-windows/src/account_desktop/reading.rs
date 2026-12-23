use super::*;
use kilogram_cli::peer_app::{ReadingChange as Change, ReadingPoint as Point, ReadingSummary as Summary, ReadingTarget as Target};
use std::time::Instant;

const DWELL: Duration = Duration::from_millis(250);

#[derive(Clone, Copy)]
struct ShownReading {
    selection: ReadingSelection,
    binding: u64,
    cut: u64,
    jump_target: Option<Point>,
}

#[derive(Default)]
pub(super) struct ReadingUi {
    view: ReadingView,
    selection: Option<ReadingSelection>,
    shown: Option<ShownReading>,
    gesture: Option<ShownReading>,
    visible_since: BTreeMap<[u8; 32], Instant>,
    visible: Vec<Point>,
    pub native_focus: bool,
    restored: bool,
    page_id: Option<u64>,
    jump: Option<Point>,
    search_jump: Option<Point>,
    search_surface: bool,
    reply_surface: bool,
    files_surface: bool,
    verified_direct_end: Option<Point>,
    pub direct: Option<Arc<VecDeque<HistoryRow>>>,
    pub room: Option<GroupPage>,
    anchored: bool,
    reached_end: bool,
    previous_offset: f32,
    parked_cut: Option<u64>,
}

impl ReadingUi {
    pub fn busy(&self) -> bool {
        self.view.pending
    }

    #[cfg(debug_assertions)]
    pub fn qualification_view(&self) -> serde_json::Value {
        serde_json::json!({"summaries": self.view.summaries.iter().collect::<Vec<_>>(),
            "selected":self.summary(), "visible":self.visible, "pending":self.view.pending,
            "position":self.page_id, "problem":self.view.problem})
    }

    #[cfg(debug_assertions)]
    pub fn qualification_count(&self, target: Target) -> Option<usize> {
        self.view.summaries.get(&target)?.as_ref().map(|summary| summary.exact_count)
    }

    pub fn ingress(&mut self, input: &egui::RawInput) {
        if input.events.iter().any(|event| matches!(event,
            egui::Event::PointerButton { pressed: true, button: egui::PointerButton::Primary, .. }
            | egui::Event::Key { pressed: true, key: egui::Key::Enter | egui::Key::Space, .. })) {
            self.gesture = self.shown;
        }
    }

    pub fn begin(&mut self, handle: &AppHandle, selection: Option<ReadingSelection>) {
        if self.selection != selection {
            self.selection = selection;
            self.shown = None;
            self.gesture = None;
            self.normal_history();
            self.restored = false;
        }
        handle.reading_select(selection);
        if let Some(view) = handle.reading_view() {
            self.view = view;
        }
        self.visible.clear();
    }

    pub fn normal_history(&mut self) {
        self.direct = None;
        self.room = None;
        self.anchored = false;
        self.jump = None;
        self.visible_since.clear();
        self.reached_end = true;
        self.restored = true;
        self.verified_direct_end = None;
        self.previous_offset = 0.0;
        self.parked_cut = None;
    }

    pub fn badge(&self, targets: impl IntoIterator<Item = Target>) -> String {
        let mut sum = 0;
        let mut uncertain = false;
        let mut incomplete = false;
        for target in targets {
            if let Some(summary) = self.view.summaries.get(&target) {
                if let Some(summary) = summary {
                    sum += summary.exact_count;
                    incomplete |= summary.overflow;
                } else {
                    uncertain = true;
                }
            }
        }
        match (sum, incomplete, uncertain) {
            (0, true, _) => "Неполный учёт".into(),
            (0, false, true) => "?".into(),
            (0, false, false) => String::new(),
            (_, true, _) | (_, _, true) => format!("{sum}+"),
            _ => sum.to_string(),
        }
    }

    fn summary(&self) -> Option<&Summary> {
        let selection = self.selection?;
        if self.view.expanded != Some(selection) { return None; }
        self.view.summaries.get(&selection.target)?.as_ref()
    }

    pub fn search_selection(&self) -> Option<ReadingSelection> {
        self.selection
    }

    pub fn search_binding(&self, selection: ReadingSelection) -> Option<u64> {
        if self.selection != Some(selection) { return None; }
        self.summary().map(|summary| summary.binding)
    }

    pub fn reply_projection(&self) -> Option<u64> {
        self.view.projection
    }

    pub fn search_surface(&mut self, preview: bool, reset_dwell: bool, jump: Option<Point>) {
        self.search_surface = preview;
        if reset_dwell {
            self.search_jump = jump;
            self.visible.clear();
            self.visible_since.clear();
        }
    }

    pub fn reply_surface(&mut self, open: bool) {
        if self.reply_surface != open {
            self.reply_surface = open;
            self.visible.clear();
            self.visible_since.clear();
        }
    }

    pub fn files_surface(&mut self, open: bool) {
        if self.files_surface != open {
            self.files_surface = open;
            self.visible.clear();
            self.visible_since.clear();
        }
    }

    pub fn visible(&mut self, ui: &egui::Ui, response: &egui::Response, point: Option<Point>) {
        let Some(point) = point else { return };
        let jump = if self.search_surface { &mut self.search_jump } else { &mut self.jump };
        if !self.reply_surface && !self.files_surface && *jump == Some(point) {
            response.scroll_to_me(Some(egui::Align::TOP));
            *jump = None;
            self.visible_since.clear();
        }
        let clip = ui.clip_rect();
        if !clip.contains(response.rect.min) || response.rect.right() > clip.right() {
            return;
        }
        let line = egui::Rect::from_min_max(response.rect.min, egui::pos2(response.rect.right(),
            response.rect.bottom().min(response.rect.top() + ui.text_style_height(&egui::TextStyle::Body))));
        if line.is_positive() && clip.contains_rect(line)
            && ui.ctx().layer_id_at(line.center()) == Some(ui.layer_id()) {
            self.visible.push(point);
        }
    }

    fn update_visibility(&mut self, handle: &AppHandle, ctx: &egui::Context, allowed: bool) {
        if !allowed || ctx.input(|input| input.viewport().minimized == Some(true)) {
            self.visible_since.clear();
            return;
        }
        let now = Instant::now();
        self.visible_since.retain(|event, _| self.visible.iter().any(|point| point.event() == *event));
        for point in &self.visible {
            let first = *self.visible_since.entry(point.event()).or_insert(now);
            if let Some(after) = DWELL.checked_sub(now.duration_since(first)).filter(|delay| !delay.is_zero()) {
                ctx.request_repaint_after(after);
            }
        }
        let (Some(selection), Some(summary)) = (self.selection, self.summary()) else { return };
        if self.view.pending { return; }
        let elapsed = |event: &[u8; 32]| self.visible_since.get(event).is_some_and(|start| now.duration_since(*start) >= DWELL);
        let shown = summary.exact.iter().copied().filter(|(_, event)| elapsed(event)).collect::<Vec<_>>();
        let change = if !shown.is_empty() {
            Some(Change::Visible(shown))
        } else if !self.search_surface && !self.reply_surface && !self.files_surface {
            self.visible.first().filter(|point| Some(**point) != summary.anchor && elapsed(&point.event()))
                .map(|&point| Change::Park { expected: summary.anchor_revision, point })
        } else {
            None
        };
        if let Some(change) = change {
            let _ = handle.reading_mark(selection, summary.binding, change);
        }
    }

    fn notification_visible(&self) -> Option<(Target, Vec<[u8; 32]>)> {
        let now = Instant::now();
        let target = self.selection?.target;
        let events = self.visible.iter().filter_map(|point| {
            let event = point.event();
            self.visible_since.get(&event)
                .is_some_and(|start| now.saturating_duration_since(*start) >= DWELL)
                .then_some(event)
        }).take(64).collect();
        Some((target, events))
    }

    pub fn stick_to_end(&self, verified: bool) -> bool {
        verified && self.reached_end && !self.anchored
    }

    fn scroll(&mut self, offset: f32, height: f32, total: f32, verified_end: bool) -> bool {
        let at_bottom = offset + height + 2.0 >= total;
        let deliberate_bottom = at_bottom && offset > self.previous_offset + 0.5;
        self.previous_offset = offset;
        self.reached_end = verified_end && at_bottom;
        if self.anchored { return false; }
        if self.parked_cut.is_some() && self.reached_end && deliberate_bottom {
            self.direct = None;
            self.room = None;
            self.parked_cut = None;
        }
        let captured = self.parked_cut.is_none() && !at_bottom;
        if captured {
            self.parked_cut = Some(self.summary().map_or(0, |summary| summary.cut));
        }
        captured
    }

    pub fn direct_scroll(&mut self, out: &egui::scroll_area::ScrollAreaOutput<()>, verified: bool,
        displayed: &VecDeque<HistoryRow>) {
        if self.scroll(out.state.offset.y, out.inner_rect.height(), out.content_size.y, verified) {
            self.direct = Some(Arc::new(displayed.clone()));
        }
    }

    pub fn resume_verified_direct_end(&mut self, live: &VecDeque<HistoryRow>) {
        if self.reached_end && self.verified_direct_end.is_some_and(|point| {
            live.iter().any(|row| row.reading_point.is_some_and(|shown| shown.event() == point.event()))
        }) {
            self.direct = None;
            self.verified_direct_end = None;
        }
    }

    pub fn refresh_parked_direct(&mut self, batch: &HistoryBatch) {
        let Some(ReadingSelection { target: Target::Direct(target), .. }) = self.selection else { return };
        if kilogram_runtime_ipc::ordered2::id(&batch.context).ok() != Some(target.context) {
            return;
        }
        let Some(parked) = &mut self.direct else { return };
        for update in &batch.rows {
            let old = Arc::make_mut(parked).iter_mut().find(|row| row.event_id == update.event_id);
            if let Some(old) = old
                && old.original_digest.is_some() && old.original_digest == update.original_digest
                && (old.request_id.as_str(), old.role, old.ordinal) == (update.request_id.as_str(), update.role, update.ordinal)
                && old.projection_generation <= update.projection_generation
            {
                old.version.clone_from(&update.version);
                old.edit.clone_from(&update.edit);
                old.reply = update.reply;
                old.projection_generation = update.projection_generation;
            }
        }
    }

    pub fn room_scroll(&mut self, out: &egui::scroll_area::ScrollAreaOutput<()>, page: &GroupPage) {
        if self.scroll(out.state.offset.y, out.inner_rect.height(), out.content_size.y, page.newer.is_none()) {
            self.room = Some(page.clone());
        } else if !self.anchored && self.reached_end && self.parked_cut.is_none() {
            self.room = None;
        }
    }

    pub fn receive_page(&mut self) {
        if self.view.selection != self.selection { return; }
        let Some((id, page, point)) = self.view.page.clone().filter(|(id, _, _)| self.page_id != Some(*id)) else { return };
        self.page_id = Some(id);
        self.anchored = true;
        if point.is_some() {
            self.visible_since.clear();
            self.jump = point;
        }
        match page.as_ref() {
            ReadingPage::Direct { rows, at_end, .. } => {
                self.verified_direct_end = if *at_end { rows.last().and_then(|row| row.reading_point) } else { None };
                self.direct = Some(Arc::new(rows.iter().cloned().collect()));
                if *at_end {
                    self.anchored = false;
                }
            }
            ReadingPage::Room(page) => {
                self.anchored = page.newer.is_some();
                self.room = Some(page.clone());
            }
        }
    }
}

impl AccountDesktopApp {
    pub(super) fn refresh_parked_room(&mut self, card: &GroupCard) {
        let request = self.reading.selection.zip(self.reading.summary())
            .zip(self.reading.room.as_ref())
            .filter(|(_, room)| room.id == card.id && room.head == card.head)
            .and_then(|((selection, summary), room)| room.rows.last()?.reading_point
                .map(|through| ReadingRoomProjection { selection, binding: summary.binding, through }));
        if let Some(handle) = &self.handle {
            handle.reading_room_projection(request);
        }
        let Some((_, projected)) = self.reading.view.room_projection.as_ref().filter(|(key, _)| Some(*key) == request)
            else { return };
        let Some(room) = self.reading.room.as_mut().filter(|room| room.id == projected.id && room.head == projected.head)
            else { return };
        for row in &mut room.rows {
            // Replace mutable presentation only for the same retained original.
            if let Some(current) = projected.rows.iter().find(|current| current.reading_point == row.reading_point
                && (current.id.as_str(), current.request.as_str(), current.head, current.author.as_str())
                    == (row.id.as_str(), row.request.as_str(), row.head, row.author.as_str()))
                && *row != *current
            {
                row.clone_from(current);
            }
        }
    }

    pub(super) fn reload_room_reading_position(&mut self, card: &GroupCard) {
        let Some(selection) = self.reading.selection else { return };
        let Some(page) = self.reading.room.as_ref().filter(|page| page.id == card.id && page.head != card.head) else { return };
        if self.reading.view.pending || self.reading.view.problem.is_some() {
            return;
        }
        let Some(summary) = self.reading.summary() else { return };
        let point = summary.anchor.or_else(|| page.rows.first().and_then(|row| row.reading_point));
        if let (Some(handle), Some(point)) = (&self.handle, point) {
            let _ = handle.reading_open(selection, summary.binding, point);
        }
    }

    pub(super) fn reading_begin(&mut self, view: &AccountView) {
        let target = match self.groups.selected.as_deref() {
            Some(group) => kilogram_runtime_ipc::ordered2::id(group).ok().map(Target::Room),
            None => self.active.as_ref().and_then(|active| view.contacts.iter().flat_map(|contact| &contact.conversations)
                .find(|context| context.choice.key() == *active)).map(|context| context.choice.reading_target()),
        };
        let selection = target.map(|target| ReadingSelection { target, generation: self.navigation_epoch });
        if let Some(handle) = &self.handle {
            if !self.closing && !self.close_prompt {
                self.reading.begin(handle, selection);
            }
            self.reading.receive_page();
        }
    }

    pub(super) fn reading_controls(&mut self, ui: &mut egui::Ui) {
        let Some(selection) = self.reading.selection else { return };
        let Some(summary) = self.reading.summary() else {
            if self.reading.view.expanded == Some(selection) { ui.small("Счётчик недоступен"); }
            return;
        };
        let shown = ShownReading { selection, binding: summary.binding, cut: summary.cut,
            jump_target: summary.first.or(summary.overflow_last) };
        let restore = summary.anchor.or(summary.first);
        let first = summary.first.is_some();
        let overflow = summary.overflow_last.is_some();
        let untracked = summary.untracked_history;
        let mark_possible = summary.exact_count != 0 || overflow || untracked;
        self.reading.shown = Some(shown);
        let enabled = !self.closing && !self.close_prompt && !self.reading.view.pending;
        if !self.reading.restored {
            if let Some(point) = restore {
                if enabled && let Some(handle) = &self.handle {
                    self.reading.restored = handle.reading_open(selection, shown.binding, point).is_ok();
                }
            } else {
                self.reading.restored = true;
            }
        }
        if self.search.results_shown() { return; }
        if let Some(problem) = &self.reading.view.problem { ui.small(safe(problem)); }
        let next = self.reading.view.page.as_ref().and_then(|(id, page, _)| match page.as_ref() {
            ReadingPage::Direct { at_end: false, .. } if self.reading.anchored => Some(*id),
            ReadingPage::Room(page) if self.reading.anchored && page.newer.is_some() => Some(*id),
            _ => None,
        });
        if mark_possible || next.is_some() {
            ui.horizontal_wrapped(|ui| {
                if (first || overflow) && !self.reading.search_surface {
                    let label = if first { "К новым" } else { "К последнему учтённому сообщению" };
                    let jump = ui.add_enabled(enabled, egui::Button::new(label));
                    qualify_widget!(self, "reading-open", jump);
                    if jump.clicked() && let Some(captured) = self.reading.gesture.filter(|capture|
                        capture.selection == selection && capture.binding == shown.binding)
                        && let Some(handle) = &self.handle && let Some(point) = captured.jump_target
                    {
                        let _ = handle.reading_open(selection, captured.binding, point);
                    }
                }
                if mark_possible {
                    let mark = ui.add_enabled(enabled, egui::Button::new("Отметить прочитанным"));
                    qualify_widget!(self, "reading-mark", mark);
                    if mark.clicked() && let Some(captured) = self.reading.gesture.filter(|capture|
                        capture.selection == selection && capture.binding == shown.binding) && let Some(handle) = &self.handle
                    {
                        let _ = handle.reading_mark(selection, captured.binding, Change::Through(captured.cut));
                    }
                }
                if let Some(id) = next.filter(|_| !self.reading.search_surface) {
                    let button = ui.add_enabled(enabled, egui::Button::new("К более поздним"));
                    qualify_widget!(self, "reading-next", button);
                    if button.clicked() && let Some(handle) = &self.handle { let _ = handle.reading_next(selection, id); }
                }
            });
        }
        if overflow { ui.small("Неполный учёт"); }
        if untracked { ui.small("Прежняя история не размечена"); }
        if self.reading.parked_cut.is_some_and(|cut| cut < shown.cut) { ui.small("Новые сообщения"); }
    }

    pub(super) fn finish_reading_frame(&mut self, ctx: &egui::Context) {
        let focused = self.reading.native_focus;
        #[cfg(debug_assertions)]
        let focused = focused || self.qualification.as_ref().is_some_and(|q| q.reading_observation());
        let allowed = focused && !self.closing && !self.close_prompt && !self.add_open
            && !self.notifications.covered()
            && !self.image_viewer.covered(self.frame)
            && !self.archive.open()
            && !self.forwarding.open()
            && !self.conversation_files.conflict_visible()
            && !self.help_open && !self.decision_open && !self.scope_recovery_open && !self.scope_invite_open
            && self.file_picker.is_none() && self.file_export.is_none() && self.problem.is_none()
            && self.groups.reading_uncovered(self.frame) && self.revisions.reading_uncovered();
        if let Some(handle) = &self.handle {
            self.reading.update_visibility(handle, ctx, allowed);
            let observed = allowed && !ctx.input(|input| input.viewport().minimized == Some(true));
            let actual_focus = self.reading.native_focus;
            #[cfg(debug_assertions)]
            let actual_focus = actual_focus || self.qualification.as_ref().is_some_and(|q| q.reading_observation());
            // Search, reply and file cards can be real reading surfaces, but
            // only the uncovered ordinary history suppresses a Windows attempt.
            let visible = observed && actual_focus && !self.notification_blocked();
            handle.notification_visibility(if visible { self.reading.notification_visible() } else { None });
        }
    }
}
