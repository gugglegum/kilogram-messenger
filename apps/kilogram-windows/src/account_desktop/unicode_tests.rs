//! Production bounded composer with controlled egui keys; no native IME/input.
use super::*;
use anyhow::{Context, Result, ensure};

fn edit(bundled: bool) -> Result<serde_json::Value> {
    let ctx = egui::Context::default();
    if bundled {
        crate::fonts::install(&ctx);
    }
    let mut draft = Draft::default();
    let id = egui::Id::new("unicode-bounded-editor");
    let mut run = |events: Vec<egui::Event>, focus: bool| {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 720.0),
                )),
                events,
                focused: true,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let response = draft.edit(ui, id);
                    if focus {
                        response.request_focus();
                    }
                });
            },
        );
    };
    run(vec![], true);
    let body = "АБ 第二行 🙂 e\u{301}";
    run(vec![egui::Event::Paste(body.into())], false);
    run(
        vec![egui::Event::Key {
            key: egui::Key::ArrowLeft,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }],
        false,
    );
    run(
        vec![egui::Event::Key {
            key: egui::Key::ArrowLeft,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers {
                shift: true,
                ..Default::default()
            },
        }],
        false,
    );
    let state = egui::TextEdit::load_state(&ctx, id).context("Production edit state")?;
    let selected = state.cursor.char_range().context("Selection")?;
    run(vec![egui::Event::Paste("Z".into())], false);
    let state = egui::TextEdit::load_state(&ctx, id).context("Edit state")?;
    let cursor = state.cursor.char_range().context("Cursor")?;
    Ok(
        serde_json::json!({"body":draft.text.as_str(),"utf8":draft.text.as_bytes(),"selection":[selected.primary.index,selected.secondary.index],"cursor":[cursor.primary.index,cursor.secondary.index]}),
    )
}

#[test]
fn unicode_production_composer_keeps_logical_selection_and_utf8_editing() -> Result<()> {
    let before = edit(false)?;
    let after = edit(true)?;
    ensure!(
        before == after,
        "Fallback changed logical selection/caret/edit semantics"
    );
    ensure!(
        after["selection"][0] != after["selection"][1],
        "Expected a real nonempty selection"
    );
    ensure!(
        after["body"] == "АБ 第二行 🙂 Z\u{301}",
        "Expected exact selected-scalar replacement"
    );
    let path = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE").context("Explicit evidence")?,
    )
    .canonicalize()?;
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    ensure!(path.starts_with(base), "Own composer evidence only");
    std::fs::write(
        path.join("unicode-composer-caret.json"),
        serde_json::to_vec_pretty(
            &serde_json::json!({"passed":true,"actual_production_Draft_edit":true,"controlled_egui_input":true,"physical_IME":false,"before":before,"after":after}),
        )?,
    )?;
    Ok(())
}

#[test]
fn unicode_long_editor_and_history_keep_real_wheel_scroll_and_controls() -> Result<()> {
    let text = (0..32)
        .map(|n| format!("{n:02} 中文 漢字 🙂 é e\u{301} — длинная строка"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut proofs = Vec::new();
    for editor in [true, false] {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        let mut draft = Draft::default();
        ensure!(draft.append(&text), "Bounded test draft");
        let id = egui::Id::new("unicode-scrolled-editor");
        let mut scroll_id = None;
        let mut button = egui::Rect::NOTHING;
        let mut tick = 0.0;
        let mut frame = |events: Vec<egui::Event>| -> Result<f32> {
            tick += 1.0 / 60.0;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 720.0),
                    )),
                    time: Some(tick),
                    events,
                    focused: true,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        if editor {
                            scroll_id =
                                Some(ui.make_persistent_id(egui::Id::new(("draft-viewport", id))));
                            draft.edit(ui, id);
                        } else {
                            let output =
                                history_scroller("unicode-history", 260.0, true).show(ui, |ui| {
                                    history_message(ui, &text);
                                });
                            scroll_id = Some(output.id);
                        }
                        button = ui.button("Отправить / Закрыть").rect;
                    });
                },
            );
            let state = egui::scroll_area::State::load(&ctx, scroll_id.context("Scroll ID")?)
                .context("Production scroll state")?;
            Ok(state.offset.y)
        };
        for _ in 0..3 {
            frame(vec![])?;
        }
        let before = frame(vec![])?;
        // Fixed own widget location in controlled RawInput, never OS input.
        let pointer = if editor {
            egui::pos2(100.0, 40.0)
        } else {
            egui::pos2(100.0, 120.0)
        };
        frame(vec![
            egui::Event::PointerMoved(pointer),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, if editor { -150.0 } else { 150.0 }),
                modifiers: Default::default(),
            },
        ])?;
        let mut after = before;
        for _ in 0..12 {
            after = frame(vec![])?;
        }
        drop(frame);
        ensure!(
            if editor {
                after > before
            } else {
                after < before
            },
            "Actual wheel did not move the production viewport"
        );
        ensure!(
            button.is_finite() && button.top() >= 0.0 && button.bottom() < 720.0,
            "Long text hid the controls"
        );
        ensure!(draft.text.as_str() == text, "Scrolling changed the body");
        proofs.push(serde_json::json!({"editor":editor,"before_y":before,"after_y":after,
            "controls_rect":[button.min.x,button.min.y,button.max.x,button.max.y],"UTF8_unchanged":true}));
    }
    let path = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE").context("Explicit evidence")?,
    )
    .canonicalize()?;
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    ensure!(path.starts_with(base), "Own scroll evidence only");
    std::fs::write(
        path.join("unicode-production-scroll.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
        "passed":true,"production_Draft_and_history_renderers":true,"controlled_egui_wheel":true,"OS_input":false,"rows":proofs}))?,
    )?;
    Ok(())
}
