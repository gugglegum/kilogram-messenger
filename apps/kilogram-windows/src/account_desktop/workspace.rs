use super::*;
use egui::{Align, Color32, RichText};

pub(super) fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(title).small().strong().color(ui.visuals().weak_text_color()));
}

pub(super) fn navigation_row(label: &str, selected: bool, width: f32) -> egui::Button<'_> {
    egui::Button::new(label)
        .min_size(egui::vec2(width, 31.0))
        .truncate()
        .selected(selected)
}

pub(super) fn header(ui: &mut egui::Ui, title: &str, kind: &str, status: &str, details: bool)
    -> (egui::Response, egui::Response, egui::Response, egui::Response)
{
    let responses = ui.horizontal(|ui| {
        let button = ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            let button = ui.add(egui::Button::new("Сведения").selected(details));
            let search = ui.button("Найти");
            let files = ui.button("Файлы");
            let status = ui.with_layout(egui::Layout::top_down(Align::Min), |ui| {
                ui.add(egui::Label::new(RichText::new(title).size(20.0).strong()).truncate())
                    .on_hover_text(title);
                ui.add(egui::Label::new(RichText::new(format!("{kind} · {status}")).small()).wrap())
            }).inner;
            (status, button, search, files)
        });
        button.inner
    });
    ui.separator();
    responses.inner
}

pub(super) fn details(
    ctx: &egui::Context,
    title: &str,
    open: &mut bool,
    draw: impl FnOnce(&mut egui::Ui),
) -> Option<egui::Response> {
    let mut button = None;
    if *open {
        egui::Window::new(format!("Сведения · {title}"))
            .id(egui::Id::new("conversation-details"))
            .open(open)
            .default_width(420.0)
            .default_height(310.0)
            .max_height((ctx.content_rect().height() - 115.0).max(170.0))
            .vscroll(true)
            .collapsible(false)
            .show(ctx, |ui| {
                button = Some(ui.button("Готово"));
                draw(ui);
            });
    }
    if button.as_ref().is_some_and(egui::Response::clicked) {
        *open = false;
    }
    button
}

pub(super) fn composer(
    ui: &mut egui::Ui,
    key: &str,
    draw: impl FnOnce(&mut egui::Ui),
) {
    egui::TopBottomPanel::bottom(egui::Id::new(("conversation-composer", key)))
        .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 6)))
        .default_height(138.0)
        .height_range(0.0..=ui.available_height().max(0.0))
        .show_inside(ui, draw);
}

pub(super) fn auxiliary(ui: &mut egui::Ui, id: impl std::hash::Hash, draw: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height((ui.available_height() * 0.21).clamp(54.0, 110.0))
        .scroll_source(egui::scroll_area::ScrollSource::SCROLL_BAR | egui::scroll_area::ScrollSource::MOUSE_WHEEL)
        .show(ui, draw);
}

pub(super) fn bubble(ui: &mut egui::Ui, outgoing: bool, draw: impl FnOnce(&mut egui::Ui)) {
    let origin = if outgoing { GroupHistoryOrigin::Own } else { GroupHistoryOrigin::Incoming };
    group_bubble(ui, origin, draw);
}

pub(super) fn group_bubble(
    ui: &mut egui::Ui,
    origin: GroupHistoryOrigin,
    draw: impl FnOnce(&mut egui::Ui),
) {
    let width = (ui.available_width() * 0.82).clamp(0.0, 510.0);
    let outgoing = origin == GroupHistoryOrigin::Own;
    let fill = match (ui.visuals().dark_mode, origin) {
        (true, GroupHistoryOrigin::Own) => Color32::from_rgb(35, 67, 55),
        (true, GroupHistoryOrigin::Incoming) => Color32::from_rgb(43, 48, 57),
        (false, GroupHistoryOrigin::Own) => Color32::from_rgb(222, 243, 230),
        (false, GroupHistoryOrigin::Incoming) => Color32::from_rgb(235, 239, 246),
        (_, GroupHistoryOrigin::Unknown) => ui.visuals().faint_bg_color,
    };
    let layout = if outgoing {
        egui::Layout::right_to_left(Align::Min)
    } else {
        egui::Layout::left_to_right(Align::Min)
    };
    ui.with_layout(layout, |ui| {
        ui.allocate_ui_with_layout(egui::vec2(width, 0.0), egui::Layout::top_down(Align::Min), |ui| {
            if outgoing {
                ui.set_min_width(width);
            }
            egui::Frame::new().fill(fill).corner_radius(10).inner_margin(egui::Margin::symmetric(11, 7))
                .show(ui, |ui| {
                    draw(ui);
                });
        });
    });
    ui.add_space(4.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_workspace_composer_is_below_wrapped_history_at_both_widths() {
        let body = "Длинное сообщение с историей переписки ".repeat(100);
        for size in [egui::vec2(900.0, 720.0), egui::vec2(680.0, 520.0)] {
            let ctx = egui::Context::default();
            let mut action = egui::Rect::NOTHING;
            let mut history = egui::Rect::NOTHING;
            let mut incoming = egui::Rect::NOTHING;
            let mut outgoing = egui::Rect::NOTHING;
            for _ in 0..3 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            let _ = header(ui, "Собеседник", "Личная переписка", "Напрямую", false);
                            composer(ui, "test", |ui| {
                                let mut text = String::new();
                                ui.add(egui::TextEdit::multiline(&mut text).desired_rows(3));
                                action = ui.button("Отправить").rect;
                            });
                            history = history_scroller("test", ui.available_height(), true).show(ui, |ui| {
                                bubble(ui, false, |ui| { incoming = history_message(ui, &body).rect; });
                                bubble(ui, true, |ui| { outgoing = history_message(ui, &body).rect; });
                            }).inner_rect;
                        });
                    },
                );
            }
            assert!(history.height() > 200.0, "{size:?} {history:?}");
            assert!(history.max.y <= action.min.y && action.max.y <= size.y, "{action:?} {history:?}");
            assert!(action.min.y >= size.y - 100.0, "{action:?}");
            assert!(outgoing.left() > incoming.left() + 50.0, "{outgoing:?} {incoming:?}");
            for row in [incoming, outgoing] {
                assert!(row.left() >= history.left() && row.right() <= history.right(), "{row:?} {history:?}");
                assert!(row.height() > 30.0 && row.width() <= 510.0, "{row:?}");
            }
        }
    }
}
