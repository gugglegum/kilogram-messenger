use super::*;
use kilogram_cli::peer_app::ReactionDelivery as RequestState;
use kilogram_protocol::{reactions_v1::Choice, replies_v1::Version};

const LABELS: [&str; 5] = ["Нравится", "Сердце", "Смешно", "Удивление", "Грустно"];
const DISPLAY_CACHE: usize = 32;

#[derive(Default)]
pub(super) struct ReactionUi {
    rows: VecDeque<PaintedReaction>,
}

struct PaintedReaction {
    selection: ReadingSelection,
    binding: u64,
    surface: u64,
    event: String,
    version: Version,
    view: ReactionView,
}

impl ReactionUi {
    fn presented(
        &mut self,
        handle: &AppHandle,
        selection: ReadingSelection,
        binding: u64,
        surface: u64,
        event: &str,
        version: Version,
    ) -> Option<ReactionView> {
        let prior = self.rows.iter().position(|row| {
            row.selection == selection
                && row.binding == binding
                && row.surface == surface
                && row.event == event
                && row.version == version
        });
        if let Some(view) = handle.reaction_view(selection, binding, surface, event, version) {
            if let Some(prior) = prior {
                self.rows.remove(prior);
            } else if self.rows.len() == DISPLAY_CACHE {
                self.rows.pop_front();
            }
            self.rows.push_back(PaintedReaction {
                selection,
                binding,
                surface,
                event: event.to_owned(),
                version,
                view: view.clone(),
            });
            Some(view)
        } else {
            // A brief shared-state lock must not remove the widget between pointer
            // press and release. A click always goes through exact live admission.
            prior.map(|index| self.rows[index].view.clone())
        }
    }
}

pub(super) fn surface(navigation: u64, search: Option<u64>, opened: Option<u64>) -> u64 {
    egui::Id::new(("reaction-surface", navigation, search, opened)).value()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn show(
    ui: &mut egui::Ui,
    handle: Option<&AppHandle>,
    reading: &reading::ReadingUi,
    presenter: &mut ReactionUi,
    surface: u64,
    event: &str,
    version: Option<Version>,
    enabled: bool,
    #[cfg(debug_assertions)] qualification: &mut Option<qualification::Qualification>,
) {
    let Some((handle, version)) = handle.zip(version) else {
        return;
    };
    let Some(selection) = reading.search_selection() else {
        return;
    };
    let Some(binding) = reading.search_binding(selection) else {
        return;
    };
    if !ui.clip_rect().contains(ui.cursor().min) {
        return;
    }
    let Some(view) = presenter.presented(handle, selection, binding, surface, event, version)
    else {
        return;
    };
    let Some(summary) = view.summary else {
        if view.pending_local {
            ui.small("Проверяем сохранение реакции");
        }
        if let Some(notice) = view.notice {
            ui.small(safe(&notice));
        }
        return;
    };
    let has_total = summary.totals.iter().any(|count| *count > 0);
    if !summary.can_choose
        && !has_total
        && summary.own.is_none()
        && summary.delivery.is_none()
        && !view.pending_local
        && view.notice.is_none()
    {
        return;
    }
    let version_id = match version {
        Version::OriginalText => egui::Id::new("original text"),
        Version::Edit(edit) => egui::Id::new(("edit", edit)),
        Version::FileCard => egui::Id::new("file card"),
    };
    ui.push_id((selection.generation, binding, surface, event, version_id), |ui| {
        ui.horizontal_wrapped(|ui| {
            if summary.can_choose {
                ui.add_enabled_ui(enabled && !view.pending_local, |ui| {
                    let caption = summary
                        .own
                        .map_or("Реакция", |choice| LABELS[choice.index()]);
                    let menu = ui.menu_button(caption, |ui| {
                        if summary.private {
                            ui.small("Только издателю");
                        }
                        for choice in Choice::PALETTE {
                            let response = ui.selectable_label(
                                summary.own == Some(choice),
                                LABELS[choice.index()],
                            );
                            #[cfg(debug_assertions)]
                            if let Some(q) = qualification.as_mut() {
                                q.record(
                                    format!("reaction-choice:{event}:{}", choice.index()),
                                    &response,
                                );
                            }
                            if response.clicked() {
                                if let Err(error) = handle.reaction_choose(
                                    selection,
                                    binding,
                                    surface,
                                    event,
                                    version,
                                    Some(choice),
                                ) {
                                    ui.small(safe(&error.to_string()));
                                } else {
                                    ui.close();
                                }
                            }
                        }
                        if summary.own.is_some() {
                            let response = ui.small_button("Убрать мою реакцию");
                            #[cfg(debug_assertions)]
                            if let Some(q) = qualification.as_mut() {
                                q.record(format!("reaction-clear:{event}"), &response);
                            }
                            if response.clicked() {
                                if let Err(error) = handle.reaction_choose(
                                    selection, binding, surface, event, version, None,
                                ) {
                                    ui.small(safe(&error.to_string()));
                                } else {
                                    ui.close();
                                }
                            }
                        }
                    });
                    let _ = &menu;
                    #[cfg(debug_assertions)]
                    if let Some(q) = qualification.as_mut() {
                        q.record(format!("reaction-menu:{event}"), &menu.response);
                    }
                });
            }
            if has_total {
                let totals = summary
                    .totals
                    .iter()
                    .enumerate()
                    .filter(|(_, count)| **count != 0)
                    .map(|(index, count)| format!("{} · {count}", LABELS[index]))
                    .collect::<Vec<_>>()
                    .join(", ");
                let response = ui
                    .small(totals)
                    .on_hover_text("Реакции, полученные на этом устройстве");
                let _ = &response;
                #[cfg(debug_assertions)]
                if let Some(q) = qualification.as_mut() {
                    q.record(format!("reaction-summary:{event}"), &response);
                    for (index, count) in summary
                        .totals
                        .iter()
                        .enumerate()
                        .filter(|(_, count)| **count != 0)
                    {
                        q.record(format!("reaction-total:{event}:{index}:{count}"), &response);
                    }
                }
            }
            if view.pending_local {
                ui.small("Проверяем сохранение реакции");
            } else if let Some(delivery) = summary.delivery {
                let status = match delivery {
                    RequestState::Desired | RequestState::Queued => "Сохранено, ожидает отправки",
                    RequestState::Materialized(_) => "Доставка реакции ещё не подтверждена",
                    RequestState::Delivered(_) if summary.not_applied > 0 => {
                        "Доставлено, есть отказы применения"
                    }
                    RequestState::Delivered(_) if summary.confirmed == 0 => {
                        "Доставлено, применение не подтверждено"
                    }
                    RequestState::Delivered(_) if summary.own.is_none() => {
                        "Снятие реакции доставлено"
                    }
                    RequestState::Delivered(_) => "Реакция доставлена",
                    RequestState::Retired | RequestState::RetiredOriginal(_) => {
                        "Доставка реакции больше недоступна"
                    }
                    RequestState::Superseded => "",
                };
                if !status.is_empty() {
                    let label = ui.small(status);
                    let _ = &label;
                    #[cfg(debug_assertions)]
                    if let Some(q) = qualification.as_mut() {
                        q.record(format!("reaction-status:{event}"), &label);
                    }
                }
            }
            if let Some(notice) = view.notice {
                ui.small(safe(&notice));
            }
        });
    });
}

#[cfg(all(test, debug_assertions, feature = "verification-reply-fixture"))]
mod tests {
    use super::*;
    use crate::account_desktop::qualification::tests::{
        clear_fixture_widgets, fixture_widget, widget_fixture,
    };
    use kilogram_cli::peer_app::{ReactionTestPort, ReadingSummary, ReadingTarget};

    fn pointer(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos, pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn reaction_popup_and_held_pointer_cannot_choose_replacement_version() -> anyhow::Result<()> {
        // The text is identical across both EditIds. Supply valid Port
        // projections for both versions before the first pointer press.
        let event = "same-original";
        let surface = 5;
        let v1 = Version::Edit([11; 32]);
        let v2 = Version::Edit([12; 32]);
        let target = ReadingTarget::Room([71; 32]);
        let selection = ReadingSelection { target, generation: 1 };
        let summary = |binding| ReadingSummary {
            target, binding, revision: 1, anchor_revision: 0, cut: 0,
            untracked_history: false, exact_count: 0, overflow: false, exact: Vec::new(),
            first: None, overflow_last: None, anchor: None,
        };
        for (replacement, replacement_binding, action, selected) in [
            (v2, 24, "reaction-choice:same-original:1", Some(Choice::Heart)),
            (v2, 25, "reaction-clear:same-original", None),
            (v1, 25, "reaction-clear:same-original", None),
        ] {
            let binding = 24;
            let fixture = ReactionTestPort::new()?;
            let handle = &fixture.0;
            fixture.publish(selection, binding, surface, event, v1);
            fixture.publish(selection, replacement_binding, surface, event, replacement);
            fixture.select(selection, summary(binding));
            let mut reader = reading::ReadingUi::default();
            let mut presenter = ReactionUi::default();
            let mut qualification = Some(widget_fixture());
            let ctx = egui::Context::default();
            let mut draw = |version, events, tag| {
                reader.begin(handle, Some(selection));
                clear_fixture_widgets(qualification.as_mut().unwrap());
                let _ = ctx.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 720.0))),
                    events,
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.label("Тот же показанный текст");
                        show(ui, Some(handle), &reader, &mut presenter, surface, event, Some(version), true, &mut qualification);
                    });
                });
                fixture_widget(qualification.as_ref().unwrap(), tag)
            };
            let menu = "reaction-menu:same-original";
            let old_menu = draw(v1, vec![], menu).unwrap();
            let menu_pos = old_menu.1.center();
            draw(v1, pointer(menu_pos, true), menu);
            draw(v1, pointer(menu_pos, false), action);
            let old_action = draw(v1, vec![], action).unwrap();
            draw(v1, pointer(old_action.1.center(), true), action);
            assert!(fixture.take_choice().is_none());

            fixture.select(selection, summary(replacement_binding));
            let release = draw(replacement, pointer(old_action.1.center(), false), action);
            assert!(release.is_none(), "old popup must not become the replacement popup");
            assert!(fixture.take_choice().is_none(), "late release admitted a reaction on V2");

            let new_menu = draw(replacement, vec![], menu).unwrap();
            assert_ne!(old_menu.0, new_menu.0);
            let menu_pos = new_menu.1.center();
            draw(replacement, pointer(menu_pos, true), menu);
            draw(replacement, pointer(menu_pos, false), action);
            let new_action = draw(replacement, vec![], action).unwrap();
            assert_ne!(old_action.0, new_action.0);
            draw(replacement, pointer(new_action.1.center(), true), action);
            assert!(fixture.take_choice().is_none());
            assert_eq!(draw(replacement, vec![], action).unwrap().0, new_action.0);
            draw(replacement, pointer(new_action.1.center(), false), action);
            assert_eq!(fixture.take_choice(), Some((replacement_binding, replacement, selected)));
            assert!(fixture.take_choice().is_none());
        }
        println!("REACTION_RENDER_GESTURE old_popup_closed=true same_body_edit=true binding_replacement=true clear=true fresh_exact_port=true");
        Ok(())
    }
}
