//! Actual egui widgets and the production RawInput hook, without OS automation.
use super::*;
use eframe::App;

/// Native production receive/send methods with a real worker/owner. Only the
/// stale-snapshot timing is controlled; the GUI public test supplies real input
/// widgets/GPU. Explicitly opt in after closing a fresh disposable public run.
#[test]
fn desktop_actual_send_receive_preserves_m2_across_predecessor_and_edited_draft()
-> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    let Some(home) = std::env::var_os("KILOGRAM_GUI_SEND_RECOVERY_PROFILE") else {
        println!(
            "NOT_EXERCISED actual GUI worker send fixture requires explicit completed disposable profile"
        );
        return Ok(());
    };
    let home = PathBuf::from(home).canonicalize()?;
    let allowed = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let relative = home.strip_prefix(allowed)?;
    ensure!(
        relative
            .components()
            .next()
            .is_some_and(|p| p.as_os_str().to_string_lossy().starts_with("gui-public-"))
            && home.file_name().is_some_and(|p| p == "profile"),
        "Own GUI case required"
    );
    let helpers = PathBuf::from(
        std::env::var_os("KILOGRAM_CS_TEST_IMAGE_ROOT").context("Candidate helpers")?,
    );
    let handle = AppHandle::open(
        OpenOptions {
            home,
            helper_directory: helpers,
            relay: None,
            qualification: false,
        },
        Arc::new(|| {}),
    )?;
    let mut app = AccountDesktopApp::shell(Some(handle), None, Arc::new(AtomicBool::new(false)));
    let ctx = egui::Context::default();
    let pump = |app: &mut AccountDesktopApp,
                predicate: &dyn Fn(&AccountDesktopApp) -> bool|
     -> anyhow::Result<()> {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            app.receive(&ctx);
            app.sync_drafts();
            app.publish_drafts();
            app.poll_draft_operations();
            if predicate(app) {
                return Ok(());
            }
            ensure!(
                !app.pending
                    .values()
                    .any(|p| p.state() == &SendState::Refused),
                "Native fixture new-message refusal: {:?}; ready={} waiting={}",
                app.problem,
                app.view.as_ref().is_some_and(|v| v.control_network_ready),
                app.view.as_ref().is_some_and(|v| v.network_waiting)
            );
            ensure!(
                app.close_report.is_none() && std::time::Instant::now() < deadline,
                "Native GUI observation failed: {:?}",
                app.problem
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let result = (|| -> anyhow::Result<()> {
        pump(&mut app, &|a| {
            a.view.as_ref().is_some_and(|v| {
                v.lifecycle == Lifecycle::Ready
                    && v.selected.is_some()
                    && v.control_network_ready
                    && !v.network_waiting
                    && v.contacts.iter().flat_map(|c| &c.conversations).any(|c| {
                        Some(c.choice.key()) == v.selected.as_ref().map(TargetOffer::key)
                            && c.installed
                            && c.permission_is_current()
                    })
            })
        })?;
        if let Some(owner) = app.view.as_ref().and_then(|v| v.owner.as_ref()) {
            println!(
                "GUI_NATIVE_SEND_OWNER pid={} instance={} incarnation={}",
                owner.pid, owner.instance, owner.incarnation
            );
        }
        let offer = app
            .view
            .as_ref()
            .and_then(|v| v.selected.clone())
            .context("Selected")?;
        let key = offer.key();
        app.frame = 1;
        app.gesture_target = Some(
            app.handle
                .as_ref()
                .context("Handle")?
                .present_target(&offer, 1)?,
        );
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        app.drafts
            .entry(key.clone())
            .or_default()
            .append(&format!("native-gui-M1-{nonce}"));
        app.input_consumed = false;
        println!("GUI_NATIVE_SEND_STAGE M1");
        app.send();
        pump(&mut app, &|a| {
            a.pending.get(&key).is_some_and(|p| {
                matches!(
                    p.state(),
                    SendState::Queued | SendState::Materialized | SendState::Delivered
                )
            }) && a.drafts[&key].is_empty()
        })?;
        let first = app.pending[&key].reference().clone();
        let first_state = app.pending[&key].state().clone();
        let body = format!("native-gui-M2-{nonce}");
        app.drafts.get_mut(&key).context("Draft")?.append(&body);
        app.input_consumed = false;
        println!("GUI_NATIVE_SEND_STAGE M2");
        app.send();
        let second = app.pending[&key].reference().clone();
        ensure!(!first.same_request(&second) && app.pending[&key].state() == &SendState::Checking);
        // Full production reducer called by receive, with the old receipt and
        // persisted projection deliberately arriving AFTER the real M2 ingress.
        AccountDesktopApp::observe_send(
            &mut app.pending,
            &mut app.drafts,
            &first,
            &first_state,
            Some(true),
            false,
            false,
        );
        AccountDesktopApp::observe_send(
            &mut app.pending,
            &mut app.drafts,
            &first,
            &first_state,
            None,
            false,
            true,
        );
        ensure!(
            app.pending[&key].reference().same_request(&second)
                && app.pending[&key].state().blocks_new_message()
        );
        ensure!(
            app.drafts[&key].text.as_str() == body,
            "Old receipt erased M2 draft"
        );
        let actions = app
            .handle
            .as_ref()
            .context("Handle")?
            .view()
            .context("View")?
            .receipts
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>();
        app.input_consumed = false;
        println!("GUI_NATIVE_SEND_STAGE duplicate_M2_guard");
        app.send();
        ensure!(
            app.pending[&key].reference().same_request(&second),
            "GUI admitted duplicate while reply withheld"
        );
        ensure!(
            app.handle
                .as_ref()
                .context("Handle")?
                .view()
                .context("View")?
                .receipts
                .iter()
                .map(|r| r.id)
                .collect::<Vec<_>>()
                == actions,
            "Second GUI Send created another action"
        );
        // Edit while the original receipt is withheld. Its eventual real
        // durable ACK must resolve M2 but leave this NEW revision intact.
        app.drafts
            .get_mut(&key)
            .context("Draft")?
            .append(" fresh edit");
        let edited = app.drafts[&key].text.clone();
        pump(&mut app, &|a| {
            a.pending.get(&key).is_some_and(|p| {
                p.reference().same_request(&second)
                    && matches!(
                        p.state(),
                        SendState::Queued | SendState::Materialized | SendState::Delivered
                    )
            })
        })?;
        ensure!(
            app.drafts[&key].text == edited,
            "M2 ACK erased a newer draft revision"
        );
        AccountDesktopApp::observe_send(
            &mut app.pending,
            &mut app.drafts,
            &first,
            &first_state,
            Some(true),
            false,
            false,
        );
        ensure!(
            app.drafts[&key].text == edited && app.pending[&key].reference().same_request(&second)
        );
        app.input_consumed = false;
        println!("GUI_NATIVE_SEND_STAGE independent_M3");
        app.send();
        let third = app.pending[&key].reference().clone();
        ensure!(
            !third.same_request(&second),
            "Independent next send stayed blocked"
        );
        pump(&mut app, &|a| {
            a.pending.get(&key).is_some_and(|p| {
                p.reference().same_request(&third)
                    && matches!(
                        p.state(),
                        SendState::Queued | SendState::Materialized | SendState::Delivered
                    )
            }) && a.drafts[&key].is_empty()
        })?;
        println!(
            "GUI_SEND_RECEIVE_PASS actual_facade_worker_owner=true original={} next={} predecessor_ignored=true second_Send_no_action=true edited_draft_retained=true independent_next_send=true stale_snapshot_and_withheld_UI_reply=modelled",
            second.request_id(),
            third.request_id()
        );
        Ok(())
    })();
    app.initiate_close();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while app.close_report.is_none() && std::time::Instant::now() < deadline {
        app.receive(&ctx);
        app.sync_drafts();
        app.poll_draft_operations();
        std::thread::sleep(Duration::from_millis(10));
    }
    let cleanup = app.close_report.as_ref().is_some_and(CloseReport::clean);
    println!(
        "GUI_NATIVE_SEND_CLOSURE clean={cleanup} primary={} cleanup={}",
        app.close_report
            .as_ref()
            .and_then(|r| r.primary.as_deref())
            .unwrap_or("none"),
        app.close_report
            .as_ref()
            .and_then(|r| r.cleanup.as_deref())
            .unwrap_or("none")
    );
    result?;
    ensure!(cleanup, "Native GUI worker closure not clean");
    Ok(())
}

#[test]
fn desktop_portable_profile_comes_from_executable_not_cwd_and_relative_override_refuses()
-> anyhow::Result<()> {
    let exe = PathBuf::from("C:/portable/Kilogram/app/kilogram-windows.exe");
    let ordinary = Options::for_executable(&[], &exe).map_err(anyhow::Error::msg)?;
    assert_eq!(ordinary.home, PathBuf::from("C:/portable/Kilogram/profile"));
    assert_eq!(ordinary.helpers, PathBuf::from("C:/portable/Kilogram/app"));
    let explicit =
        Options::for_executable(&["--profile".into(), "C:/disposable/profile".into()], &exe)
            .map_err(anyhow::Error::msg)?;
    assert_eq!(explicit.home, PathBuf::from("C:/disposable/profile"));
    assert!(
        Options::for_executable(&["--profile".into(), "relative/profile".into()], &exe).is_err()
    );
    assert!(
        Options::for_executable(
            &[],
            std::path::Path::new("relative/app/kilogram-windows.exe")
        )
        .is_err()
    );
    assert!(
        Options::for_executable(&[], std::path::Path::new("C:/loose/kilogram-windows.exe"))
            .is_err()
    );
    assert!(Options::for_executable(&["--unknown".into()], &exe).is_err());
    Ok(())
}

#[test]
fn desktop_background_arguments_need_scoped_case_and_bounded_coordinates() {
    let exe = std::path::Path::new("C:/portable/Kilogram/app/kilogram-windows.exe");
    for coordinates in [
        vec!["-8192", "-8192"],
        vec!["0", "0"],
        vec!["NaN", "-8192"],
        vec!["-1000001", "-8192"],
        vec!["-8192"],
    ] {
        let mut args = vec!["--qualification-background".into()];
        args.extend(coordinates.into_iter().map(std::ffi::OsString::from));
        assert!(Options::for_executable(&args, exe).is_err());
    }
}

#[test]
fn desktop_cancel_widget_needs_fresh_presentation_across_replacement_aba() -> anyhow::Result<()> {
    let ctx = egui::Context::default();
    let draw = |input, generation, shown| -> anyhow::Result<egui::Response> {
        let mut result = None;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                result = Some(cancel_button(ui, generation, shown, false));
            });
        });
        result.ok_or_else(|| anyhow::anyhow!("Cancel widget absent"))
    };
    assert!(!draw(raw(vec![]), 1, None)?.enabled());
    let old = draw(raw(vec![]), 1, Some(1))?;
    let p = old.rect.center();
    draw(
        raw(vec![egui::Event::PointerMoved(p), pointer(p, true)]),
        1,
        Some(1),
    )?;
    assert!(!draw(raw(vec![pointer(p, false)]), 2, Some(1))?.clicked());
    let current = draw(raw(vec![]), 3, Some(3))?;
    let p = current.rect.center();
    draw(
        raw(vec![egui::Event::PointerMoved(p), pointer(p, true)]),
        3,
        Some(3),
    )?;
    assert!(draw(raw(vec![pointer(p, false)]), 3, Some(3))?.clicked());
    Ok(())
}

#[test]
fn desktop_actual_help_close_widget_stays_closed_on_following_frame() -> anyhow::Result<()> {
    let ctx = egui::Context::default();
    let mut app = shell();
    app.help_open = true;
    let draw = |app: &mut AccountDesktopApp, input| {
        let mut button = None;
        let _ = ctx.run(input, |ctx| {
            button = app.help_panel(ctx);
        });
        button
    };
    // Let the actual floating egui area settle before its real down/up input.
    draw(&mut app, raw(vec![]));
    let button = draw(&mut app, raw(vec![])).ok_or_else(|| anyhow::anyhow!("help close absent"))?;
    let point = button.rect.center();
    draw(
        &mut app,
        raw(vec![egui::Event::PointerMoved(point), pointer(point, true)]),
    );
    assert!(app.help_open);
    draw(&mut app, raw(vec![pointer(point, false)]));
    assert!(!app.help_open && app.input_consumed);
    assert!(draw(&mut app, raw(vec![])).is_none());
    assert!(!app.help_open && app.gesture_decision.is_none() && app.target.is_none());
    Ok(())
}

#[test]
fn desktop_actual_history_button_identity_survives_other_widgets_but_not_another_page()
-> anyhow::Result<()> {
    let ctx = egui::Context::default();
    let draw = |input, extra: bool, page| -> anyhow::Result<egui::Response> {
        let mut response = None;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if extra {
                    ui.label("Independent status information");
                }
                response = Some(history_button(ui, "Next", "B", "next", Some(page), true));
            });
        });
        response.ok_or_else(|| anyhow::anyhow!("history button absent"))
    };
    let first = draw(raw(vec![]), false, 7)?;
    let shifted = draw(raw(vec![]), true, 7)?;
    assert_eq!(
        first.id, shifted.id,
        "no auto-ID alias when status/layout changes"
    );
    let point = shifted.rect.center();
    draw(
        raw(vec![egui::Event::PointerMoved(point), pointer(point, true)]),
        true,
        7,
    )?;
    assert!(draw(raw(vec![pointer(point, false)]), true, 7)?.clicked());
    draw(raw(vec![pointer(point, true)]), true, 7)?;
    assert!(
        !draw(raw(vec![pointer(point, false)]), true, 8)?.clicked(),
        "old press cannot page an unseen continuation"
    );
    Ok(())
}

#[test]
fn desktop_actual_history_scroll_transition_does_not_steal_next_button_press() -> anyhow::Result<()>
{
    for legacy_drag in [true, false] {
        let ctx = egui::Context::default();
        let draw = |input, more: bool, long: bool| -> anyhow::Result<Option<egui::Response>> {
            let mut next = None;
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    history_button(ui, "First", "B", "first", None, true);
                    if more {
                        next = Some(history_button(ui, "Next", "B", "next", Some(7), true));
                    }
                    let area = history_scroller("B", 180.0, true);
                    // Exact previous production/default SDK preset, solely for
                    // the controlled before/after layout fixture. No account data.
                    let area = if legacy_drag {
                        area.scroll_source(egui::scroll_area::ScrollSource::ALL)
                    } else {
                        area
                    };
                    area.show(ui, |ui| {
                        for _ in 0..if long { 20 } else { 2 } {
                            ui.allocate_space(egui::vec2(300.0, 30.0));
                        }
                    });
                });
            });
            Ok(next)
        };
        draw(raw(vec![]), false, true)?;
        draw(raw(vec![]), false, true)?;
        let next = draw(raw(vec![]), true, false)?.ok_or_else(|| anyhow::anyhow!("Next absent"))?;
        let point = next.rect.center();
        draw(
            raw(vec![egui::Event::PointerMoved(point), pointer(point, true)]),
            true,
            false,
        )?;
        let dragged = ctx.dragged_id();
        let released = draw(raw(vec![pointer(point, false)]), true, false)?
            .ok_or_else(|| anyhow::anyhow!("Next absent"))?;
        if legacy_drag {
            assert!(
                !released.clicked() && dragged.is_some(),
                "old drag viewport must reproduce the stolen press"
            );
        } else {
            assert!(
                released.clicked() && dragged.is_none(),
                "production wheel/bar history keeps Next clickable"
            );
        }
        println!(
            "GUI_SCROLL_TRANSITION legacy_drag={legacy_drag} clicked={} drag_captured={}",
            released.clicked(),
            dragged.is_some()
        );
    }
    Ok(())
}

#[test]
fn desktop_early_contact_hit_uses_the_actual_egui_layer_not_a_covered_rectangle()
-> anyhow::Result<()> {
    let ctx = egui::Context::default();
    let mut contact = None;
    let _ = ctx.run(raw(vec![]), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            contact = Some(ui.button("B"));
        });
    });
    let first = contact
        .take()
        .ok_or_else(|| anyhow::anyhow!("contact absent"))?;
    assert!(contact_hit(
        &ctx,
        first.rect.center(),
        first.rect,
        first.layer_id
    ));
    let _ = ctx.run(raw(vec![]), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            contact = Some(ui.button("B"));
        });
        egui::Area::new(egui::Id::new("blocking-drawer"))
            .order(egui::Order::Foreground)
            .fixed_pos(first.rect.min)
            .show(ctx, |ui| {
                ui.allocate_exact_size(egui::vec2(200.0, 80.0), egui::Sense::click());
            });
    });
    let covered = contact.ok_or_else(|| anyhow::anyhow!("contact absent"))?;
    assert!(!contact_hit(
        &ctx,
        covered.rect.center(),
        covered.rect,
        covered.layer_id
    ));
    Ok(())
}

fn shell() -> AccountDesktopApp {
    AccountDesktopApp::shell(None, None, Arc::new(AtomicBool::new(false)))
}
#[test]
fn desktop_composer_focus_is_one_shot_after_exact_display_and_not_after_aba() -> anyhow::Result<()>
{
    let ctx = egui::Context::default();
    let mut pending = Some(("B".to_owned(), 4));
    let mut draft = Draft::default();
    let draw = |pending: &mut Option<(String, u64)>, draft: &mut Draft, epoch, displayed, input| {
        let mut contact_center = egui::Pos2::ZERO;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                contact_center = ui.button("Select contact").rect.center();
                let response = draft.edit(ui, editor_id("B"));
                focus_composer(pending, "B", epoch, displayed, &response);
                let _ = ui.button("Next control");
            });
        });
        contact_center
    };
    let press = draw(&mut pending, &mut draft, 4, false, raw(vec![]));
    assert!(pending.is_some());
    assert_ne!(ctx.memory(|m| m.focused()), Some(editor_id("B")));
    draw(
        &mut pending,
        &mut draft,
        4,
        true,
        raw(vec![egui::Event::PointerMoved(press), pointer(press, true)]),
    );
    assert!(
        pending.is_some(),
        "Keep the hint until contact mouse release; do not focus under a held click"
    );
    assert_ne!(ctx.memory(|m| m.focused()), Some(editor_id("B")));
    draw(
        &mut pending,
        &mut draft,
        4,
        true,
        raw(vec![pointer(press, false)]),
    );
    assert!(pending.is_none());
    assert_eq!(ctx.memory(|m| m.focused()), Some(editor_id("B")));
    draw(
        &mut pending,
        &mut draft,
        4,
        true,
        raw(vec![egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]),
    );
    draw(&mut pending, &mut draft, 4, true, raw(vec![]));
    assert_ne!(
        ctx.memory(|m| m.focused()),
        Some(editor_id("B")),
        "One-shot focus must not steal Tab navigation"
    );
    pending = Some(("B".into(), 4));
    draw(&mut pending, &mut draft, 6, true, raw(vec![]));
    assert!(pending.is_none());
    assert_ne!(
        ctx.memory(|m| m.focused()),
        Some(editor_id("B")),
        "ABA must discard the old focus hint"
    );
    Ok(())
}
#[test]
fn desktop_empty_or_unresolved_composer_does_not_offer_another_send() {
    let mut draft = Draft::default();
    assert!(!composer_can_send(true, &draft));
    assert!(draft.append("native literal /accept"));
    assert!(composer_can_send(true, &draft));
    assert!(!composer_can_send(false, &draft));
    draft.clear_revision(draft.revision);
    assert!(!composer_can_send(true, &draft));
    // Both Enter and the actual button consume this same eligibility value.
    let ctx = egui::Context::default();
    let _ = ctx.run(raw(vec![]), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            assert!(
                !send_button(ui, composer_can_send(true, &draft), "B", 1, draft.revision).enabled()
            );
        });
    });
}
#[test]
fn desktop_actual_message_bubbles_wrap_both_directions_inside_available_width() -> anyhow::Result<()>
{
    let body = "Длинный текст: проверка прокрутки, фокуса и доступности кнопок. ".repeat(22);
    for width in [360.0, 900.0] {
        for incoming in [false, true] {
            for corrected in [false, true] {
                let ctx = egui::Context::default();
                let mut rect = None;
                let mut input = raw(vec![]);
                input.screen_rect = Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 720.0),
                ));
                let _ = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let layout = if incoming {
                            egui::Layout::left_to_right(egui::Align::TOP)
                        } else {
                            egui::Layout::right_to_left(egui::Align::TOP)
                        };
                        ui.with_layout(layout, |ui| {
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                let response = if corrected {
                                    history_message(ui, &body)
                                } else {
                                    ui.set_max_width(520.0);
                                    ui.label(&body)
                                };
                                rect = Some(response.rect);
                            });
                        });
                    });
                });
                let rect = rect.ok_or_else(|| anyhow::anyhow!("Actual message label absent"))?;
                let wrapped = rect.width() < width && rect.height() > 40.0;
                assert_eq!(
                    wrapped, corrected,
                    "width={width} incoming={incoming} corrected={corrected} rect={rect:?}"
                );
                println!(
                    "NATIVE_BUBBLE_LAYOUT width={width} incoming={incoming} corrected={corrected} wrapped={wrapped} rect={rect:?}"
                );
            }
        }
    }
    Ok(())
}
#[test]
fn desktop_private_invitation_channel_does_not_emit_os_clipboard_command() {
    for private in [false, true] {
        let ctx = egui::Context::default();
        let output = ctx.run(raw(vec![]), |ctx| {
            invitation_clipboard(ctx, "controlled-public-fixture", private)
        });
        let copies: Vec<_> = output
            .platform_output
            .commands
            .iter()
            .filter_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        if private {
            assert!(copies.is_empty());
        } else {
            assert_eq!(copies, vec!["controlled-public-fixture"]);
        }
    }
}
fn raw(events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(900.0, 720.0),
        )),
        events,
        ..Default::default()
    }
}
fn pointer(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    }
}
fn buttons(
    ctx: &egui::Context,
    input: egui::RawInput,
    generation: u64,
    shown: Option<u64>,
) -> (Option<Decision>, [egui::Rect; 2]) {
    let mut result = (None, [egui::Rect::NOTHING; 2]);
    let _ = ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let (action, responses) = decision_buttons(ui, generation, shown, false, false);
            result = (action, [responses[0].rect, responses[1].rect]);
        });
    });
    result
}

#[test]
fn desktop_widgets_first_frame_and_replacement_mouse_up_require_fresh_gesture() {
    let ctx = egui::Context::default();
    let (_, rects) = buttons(&ctx, raw(vec![]), 10, None);
    let point = rects[0].center();
    assert!(
        buttons(&ctx, raw(vec![pointer(point, true)]), 10, None)
            .0
            .is_none()
    );
    assert!(
        buttons(&ctx, raw(vec![pointer(point, false)]), 10, None)
            .0
            .is_none()
    );
    let (_, rects) = buttons(&ctx, raw(vec![]), 10, Some(10));
    let point = rects[0].center();
    assert!(
        buttons(&ctx, raw(vec![pointer(point, true)]), 10, Some(10))
            .0
            .is_none()
    );
    // Y arrived between mouse-down for X and mouse-up. The frozen grant is X.
    assert!(
        buttons(&ctx, raw(vec![pointer(point, false)]), 11, Some(10))
            .0
            .is_none()
    );
    let (_, rects) = buttons(&ctx, raw(vec![]), 11, Some(11));
    let point = rects[0].center();
    assert!(
        buttons(&ctx, raw(vec![pointer(point, true)]), 11, Some(11))
            .0
            .is_none()
    );
    assert!(
        buttons(&ctx, raw(vec![pointer(point, false)]), 11, Some(11)).0 == Some(Decision::Accept)
    );
    // Reopened X is not the former generation; a late release cannot decline it.
    let (_, rects) = buttons(&ctx, raw(vec![]), 11, Some(11));
    let point = rects[1].center();
    buttons(&ctx, raw(vec![pointer(point, true)]), 11, Some(11));
    assert!(
        buttons(&ctx, raw(vec![pointer(point, false)]), 12, Some(11))
            .0
            .is_none()
    );
}

#[test]
fn desktop_raw_input_binds_late_ime_to_original_draft_and_unbound_text_stays_unbound() {
    let ctx = egui::Context::default();
    let mut app = shell();
    app.active = Some("B".into());
    app.last_editor = Some("B".into());
    ctx.memory_mut(|m| m.request_focus(editor_id("B")));
    let mut input = raw(vec![egui::Event::Text(
        "while-selection-unconfirmed".into(),
    )]);
    app.raw_input_hook(&ctx, &mut input);
    assert!(input.events.is_empty());
    assert_eq!(app.unbound.text.as_str(), "while-selection-unconfirmed");
    assert!(!app.drafts.contains_key("B"));
    app.ime.preedit("に", Some("B"), app.navigation_epoch);
    app.advance_navigation();
    app.active = Some("C".into());
    let mut late = raw(vec![egui::Event::Ime(egui::ImeEvent::Commit(
        "日本語".into(),
    ))]);
    app.raw_input_hook(&ctx, &mut late);
    assert!(late.events.is_empty());
    assert!(app.unbound.text.ends_with("日本語"));
    assert!(!app.drafts.contains_key("B"));
    assert!(!app.drafts.contains_key("C"));
    assert!(!app.send_key);
}

#[test]
fn desktop_raw_frame_not_layout_pass_is_ingress_epoch_and_close_is_idempotent() {
    let ctx = egui::Context::default();
    let mut app = shell();
    let mut input = raw(vec![]);
    app.raw_input_hook(&ctx, &mut input);
    let frame = app.frame;
    let mut passes = 0;
    let _ = ctx.run(input, |ctx| {
        app.paint(ctx);
        passes += 1;
        if passes == 1 {
            ctx.request_discard("controlled second layout pass");
        }
    });
    assert!(passes >= 2);
    assert_eq!(app.frame, frame);
    app.initiate_close();
    app.initiate_close();
    assert!(app.closing);
    assert!(app.gesture_target.is_none() && app.gesture_decision.is_none());
}
#[test]
fn desktop_dirty_volatile_close_requires_explicit_unsaved_choice() {
    let mut app = shell();
    assert!(app.unbound.append("not-yet-protected"));
    app.initiate_close();
    assert!(!app.closing && app.close_prompt && app.draft_close_error.is_some());
    assert_eq!(app.unbound.text.as_str(), "not-yet-protected");
    app.cancel_draft_close();
    assert!(!app.close_prompt && !app.closing && !app.draft_flush_confirmed);
    app.draft_explicit_unsaved = true;
    app.initiate_close();
    assert!(app.closing && !app.draft_flush_confirmed && app.draft_explicit_unsaved);
}

#[test]
fn desktop_actual_multiline_draft_keeps_send_visible_and_clickable() -> anyhow::Result<()> {
    for bounded in [false, true] {
        let ctx = egui::Context::default();
        let mut draft = Draft::default();
        assert!(draft.append(&"Длинная строка\n".repeat(40)));
        let id = egui::Id::new("multiline-layout");
        let draw = |draft: &mut Draft, input| -> anyhow::Result<egui::Response> {
            let mut response = None;
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.add_space(240.0);
                    if bounded {
                        draft.edit(ui, id);
                    } else {
                        // Previous SDK-only sizing: desired_rows is a minimum.
                        ui.add(
                            egui::TextEdit::multiline(&mut *draft.text)
                                .id(id)
                                .desired_rows(3)
                                .desired_width(f32::INFINITY),
                        );
                    }
                    response = Some(send_button(ui, true, "B", 1, draft.revision));
                });
            });
            response.ok_or_else(|| anyhow::anyhow!("Send absent"))
        };
        draw(&mut draft, raw(vec![]))?;
        let send = draw(&mut draft, raw(vec![]))?;
        let visible = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 720.0))
            .contains_rect(send.rect);
        assert_eq!(visible, bounded);
        let point = send.rect.center();
        draw(
            &mut draft,
            raw(vec![egui::Event::PointerMoved(point), pointer(point, true)]),
        )?;
        let clicked = draw(&mut draft, raw(vec![pointer(point, false)]))?.clicked();
        assert_eq!(clicked, bounded);
        assert_eq!(draft.text.as_str(), "Длинная строка\n".repeat(40));
        println!(
            "GUI_MULTILINE_LAYOUT bounded={bounded} footer_visible={visible} actual_click={clicked}"
        );
    }
    Ok(())
}

#[test]
fn desktop_actual_textedit_bounds_unicode_and_old_receipt_cannot_clear_new_draft() {
    let ctx = egui::Context::default();
    let mut draft = Draft::default();
    let id = egui::Id::new("bounded-composer");
    let _ = ctx.run(raw(vec![]), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            draft.edit(ui, id);
        });
    });
    ctx.memory_mut(|m| m.request_focus(id));
    let _ = ctx.run(raw(vec![egui::Event::Paste("я".repeat(2048))]), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            draft.edit(ui, id);
        });
    });
    assert_eq!(draft.text.len(), 4096);
    let old = draft.revision;
    let _ = ctx.run(raw(vec![egui::Event::Text("x".into())]), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            draft.edit(ui, id);
        });
    });
    assert_eq!(draft.text.len(), 4096);
    assert!(draft.rejected);
    draft.clear_revision(old);
    assert!(draft.is_empty());
    assert!(draft.append("newer edit"));
    draft.clear_revision(old);
    assert_eq!(draft.text.as_str(), "newer edit");
}

#[test]
fn desktop_actual_textedit_ime_preedit_is_not_sendable_and_late_aba_commit_is_unbound() {
    let ctx = egui::Context::default();
    let mut app = shell();
    app.active = Some("B".into());
    app.last_editor = Some("B".into());
    app.drafts.entry("B".into()).or_default().append("plain ");
    let edit = |app: &mut AccountDesktopApp, input| {
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                app.drafts
                    .entry("B".into())
                    .or_default()
                    .edit(ui, editor_id("B"));
            });
        });
    };
    edit(&mut app, raw(vec![]));
    ctx.memory_mut(|m| m.request_focus(editor_id("B")));
    let mut state = egui::text_edit::TextEditState::load(&ctx, editor_id("B")).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::one(
            egui::text::CCursor::new(6),
        )));
    state.store(&ctx, editor_id("B"));
    let mut enabled = raw(vec![egui::Event::Ime(egui::ImeEvent::Enabled)]);
    app.raw_input_hook(&ctx, &mut enabled);
    edit(&mut app, enabled);
    assert!(!app.ime.waiting(), "IME enabled is not active composition");
    let mut preedit = raw(vec![egui::Event::Ime(egui::ImeEvent::Preedit(
        "日本".into(),
    ))]);
    app.raw_input_hook(&ctx, &mut preedit);
    edit(&mut app, preedit);
    assert_eq!(app.drafts["B"].text.as_str(), "plain ");
    assert!(app.ime.waiting());
    let mut commit = raw(vec![egui::Event::Ime(egui::ImeEvent::Commit(
        "日本".into(),
    ))]);
    app.raw_input_hook(&ctx, &mut commit);
    edit(&mut app, commit);
    assert_eq!(app.drafts["B"].text.as_str(), "plain 日本");
    assert!(!app.ime.waiting());
    let mut preedit = raw(vec![egui::Event::Ime(egui::ImeEvent::Preedit(
        "late".into(),
    ))]);
    app.raw_input_hook(&ctx, &mut preedit);
    edit(&mut app, preedit);
    app.advance_navigation();
    app.active = Some("C".into());
    app.advance_navigation();
    app.active = Some("B".into());
    let mut late = raw(vec![egui::Event::Ime(egui::ImeEvent::Commit(
        "late".into(),
    ))]);
    app.raw_input_hook(&ctx, &mut late);
    edit(&mut app, late);
    assert_eq!(app.drafts["B"].text.as_str(), "plain 日本");
    assert_eq!(app.unbound.text.as_str(), "late");
}

#[test]
fn desktop_actual_textedit_equal_replacement_fences_old_send_clear() {
    let ctx = egui::Context::default();
    let mut draft = Draft::default();
    assert!(draft.append("same body"));
    let old = draft.revision;
    let id = egui::Id::new("equal-replacement");
    let _ = ctx.run(raw(vec![]), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            draft.edit(ui, id);
        });
    });
    ctx.memory_mut(|m| m.request_focus(id));
    let mut state = egui::text_edit::TextEditState::load(&ctx, id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(draft.text.chars().count()),
        )));
    state.store(&ctx, id);
    let _ = ctx.run(raw(vec![egui::Event::Text("same body".into())]), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            draft.edit(ui, id);
        });
    });
    assert_eq!(draft.text.as_str(), "same body");
    assert!(
        draft.revision > old,
        "Real TextEdit equal replacement is still a new edit"
    );
    draft.clear_revision(old);
    assert_eq!(draft.text.as_str(), "same body");
}

#[test]
fn desktop_late_local_edit_stays_above_system_revision_without_body_substitution() {
    let mut draft = Draft::default();
    assert!(draft.append("old saved"));
    draft.acknowledged = Some(1);
    assert!(draft.append(" + late edit"));
    draft.queued = Some(2);
    let newer = draft.text.clone();
    draft.advance_after_fence(2);
    assert_eq!(draft.text.as_str(), newer.as_str());
    assert_eq!(draft.revision, 3);
    assert_eq!(draft.acknowledged, None);
    assert_eq!(draft.queued, None);
    draft.clear_revision(1);
    draft.clear_revision(2);
    assert_eq!(draft.text.as_str(), newer.as_str());
    draft.revision = u64::MAX;
    draft.advance_after_fence(u64::MAX);
    assert_eq!(draft.revision, u64::MAX);
    assert!(draft.save_problem.is_some());
    assert_eq!(draft.text.as_str(), newer.as_str());
}

#[test]
fn desktop_close_ingress_freezes_text_paste_and_late_ime_but_keeps_escape() {
    for mode in 0..3 {
        let ctx = egui::Context::default();
        let mut app = shell();
        app.active = Some("B".into());
        app.last_editor = Some("B".into());
        app.drafts
            .entry("B".into())
            .or_default()
            .append("committed");
        app.unbound.append("unbound");
        ctx.memory_mut(|m| m.request_focus(editor_id("B")));
        app.ime.preedit("late", Some("B"), app.navigation_epoch);
        app.close_prompt = mode == 0;
        app.closing = mode == 1;
        let mut input = raw(vec![
            egui::Event::Text("new".into()),
            egui::Event::Paste("paste".into()),
            egui::Event::Ime(egui::ImeEvent::Commit("ime".into())),
            egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        if mode == 2 {
            input
                .viewports
                .entry(input.viewport_id)
                .or_default()
                .events
                .push(egui::ViewportEvent::Close);
        }
        app.raw_input_hook(&ctx, &mut input);
        assert_eq!(app.drafts["B"].text.as_str(), "committed");
        assert_eq!(app.unbound.text.as_str(), "unbound");
        assert!(!app.ime.waiting());
        assert!(!app.send_key);
        assert!(!input.events.iter().any(|e| matches!(
            e,
            egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Ime(_)
        )));
        assert!(input.events.iter().any(|e| matches!(
            e,
            egui::Event::Key {
                key: egui::Key::Escape,
                ..
            }
        )));
    }
}

#[test]
fn desktop_actual_send_widget_cannot_retarget_held_press_across_context_aba_or_new_edit()
-> anyhow::Result<()> {
    let ctx = egui::Context::default();
    let draw = |input, key: &str, generation, revision| -> anyhow::Result<egui::Response> {
        let mut result = None;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                result = Some(send_button(ui, true, key, generation, revision));
            });
        });
        result.ok_or_else(|| anyhow::anyhow!("Test widget absent"))
    };
    let b = draw(raw(vec![]), "B", 1, 7)?;
    let point = b.rect.center();
    draw(raw(vec![pointer(point, true)]), "B", 1, 7)?;
    assert!(!draw(raw(vec![pointer(point, false)]), "C", 2, 3)?.clicked());
    let c = draw(raw(vec![]), "C", 2, 3)?;
    let point = c.rect.center();
    draw(raw(vec![pointer(point, true)]), "C", 2, 3)?;
    assert!(draw(raw(vec![pointer(point, false)]), "C", 2, 3)?.clicked());
    let b = draw(raw(vec![]), "B", 3, 7)?;
    let point = b.rect.center();
    draw(raw(vec![pointer(point, true)]), "B", 3, 7)?;
    assert!(!draw(raw(vec![pointer(point, false)]), "B", 5, 7)?.clicked());
    let b = draw(raw(vec![]), "B", 5, 7)?;
    let point = b.rect.center();
    draw(raw(vec![pointer(point, true)]), "B", 5, 7)?;
    assert!(!draw(raw(vec![pointer(point, false)]), "B", 5, 8)?.clicked());
    Ok(())
}
