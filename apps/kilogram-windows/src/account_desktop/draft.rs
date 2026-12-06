use eframe::egui;
use zeroize::{Zeroize, Zeroizing};

#[derive(Default)]
pub(super) struct Draft {
    pub text: Zeroizing<String>,
    pub reply: Option<kilogram_protocol::replies_v1::CapturedTarget>,
    pub revision: u64,
    pub rejected: bool,
    pub reference: Option<kilogram_cli::peer_app::DraftRef>,
    pub context: Option<kilogram_cli::peer_app::DraftContext>,
    pub acknowledged: Option<u64>,
    pub queued: Option<u64>,
    pub persistence_expected: bool,
    pub save_problem: Option<String>,
}
impl Draft {
    /// Keep a newer local edit above a subsequently observed system fence.
    /// The text is NEVER substituted by this counter adjustment.
    pub fn advance_after_fence(&mut self, fence: u64) {
        if let Some(next) = self.revision.max(fence).checked_add(1) {
            self.revision = next;
            self.acknowledged = None;
            self.queued = None;
            self.save_problem = None;
        } else {
            self.save_problem = Some("Счётчик черновика исчерпан; текст остаётся в окне".into());
        }
    }
    pub fn status(&self) -> &str {
        if self.reference.is_none() {
            return "Черновик пока только в этом окне";
        }
        if self.save_problem.is_some() {
            "Сохранение черновика не подтверждено"
        } else if self.acknowledged == Some(self.revision) {
            "Черновик сохранён на этом устройстве"
        } else {
            "Сохраняю черновик…"
        }
    }
    pub fn edit(&mut self, ui: &mut egui::Ui, id: egui::Id) -> egui::Response {
        let previous = self.text.clone();
        let mut bounded = crate::fresh_onboarding::BoundedEdit {
            text: &mut self.text,
            rejected: false,
        };
        // desired_rows is a MINIMUM in egui, not a height limit. Keep a
        // legitimate multiline draft from pushing Send outside the window.
        let response = egui::ScrollArea::vertical()
            .id_salt(("draft-viewport", id))
            .max_height(96.0)
            .scroll_source(
                egui::scroll_area::ScrollSource::SCROLL_BAR
                    | egui::scroll_area::ScrollSource::MOUSE_WHEEL,
            )
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut bounded)
                        .id(id)
                        .hint_text("Напишите сообщение")
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                )
            })
            .inner;
        if bounded.rejected || self.revision == u64::MAX {
            self.text = previous;
            self.rejected = true;
            ui.ctx()
                .data_mut(|d| d.remove::<egui::text_edit::TextEditState>(id));
        } else if response.changed() || self.text.as_str() != previous.as_str() {
            self.revision += 1;
            self.rejected = false;
        }
        response
    }
    pub fn append(&mut self, text: &str) -> bool {
        if text.len() > 4096usize.saturating_sub(self.text.len()) || self.revision == u64::MAX {
            self.rejected = true;
            return false;
        }
        self.text.push_str(text);
        self.revision += 1;
        self.rejected = false;
        true
    }
    pub fn clear_revision(&mut self, revision: u64) {
        if self.revision == revision && self.revision != u64::MAX {
            self.text.zeroize();
            self.reply = None;
            self.revision += 1;
        }
    }
    pub fn set_reply(&mut self, reply: Option<kilogram_protocol::replies_v1::CapturedTarget>) {
        if self.reply != reply {
            if let Some(revision) = self.revision.checked_add(1) {
                self.reply = reply;
                self.revision = revision;
            } else {
                self.save_problem = Some("Счётчик черновика исчерпан; ответ остаётся в окне".into());
            }
        }
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn has_value(&self) -> bool {
        !self.is_empty() || self.reply.is_some()
    }
}
