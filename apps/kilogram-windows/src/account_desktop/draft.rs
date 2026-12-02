use eframe::egui;
use zeroize::{Zeroize, Zeroizing};

#[derive(Default)]
pub(super) struct Draft {
    pub text: Zeroizing<String>,
    pub revision: u64,
    pub rejected: bool,
}
impl Draft {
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
        } else if self.text.as_str() != previous.as_str() {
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
            self.revision += 1;
        }
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}
