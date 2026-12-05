//! Production chat rendering; only per-context observations are controlled.
//! No OS window/input or physical-network claim. The actual owner supplies the
//! opaque pair/context bindings, and remains normally owned and joined.
use super::*;
use anyhow::{Context, Result, ensure};
use std::time::Instant;

fn texts(shape: &egui::epaint::Shape, output: &mut Vec<String>) {
    match shape {
        egui::epaint::Shape::Text(t) => output.push(t.galley.job.text.clone()),
        egui::epaint::Shape::Vec(children) => {
            for child in children {
                texts(child, output);
            }
        }
        _ => {}
    }
}
fn render(
    app: &mut AccountDesktopApp,
    ctx: &egui::Context,
    view: &AccountView,
    key: &str,
) -> Vec<String> {
    app.active = Some(key.into());
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 720.0),
            )),
            ..Default::default()
        },
        |ctx| app.chat(ctx, view),
    );
    let mut rendered = Vec::new();
    for shape in output.shapes {
        texts(&shape.shape, &mut rendered);
    }
    rendered
}

#[test]
fn contact_flow_selected_context_and_expiry_use_the_actual_chat_formatter() -> Result<()> {
    let home = PathBuf::from(
        std::env::var_os("KILOGRAM_GUI_SEND_RECOVERY_PROFILE")
            .context("Explicit completed disposable profile required")?,
    )
    .canonicalize()?;
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let relative = home.strip_prefix(&base)?;
    ensure!(
        relative
            .components()
            .next()
            .is_some_and(|p| p.as_os_str().to_string_lossy().starts_with("gui-public-"))
            && home.file_name().is_some_and(|p| p == "profile"),
        "Own completed fixture only"
    );
    let evidence =
        PathBuf::from(std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE").context("Evidence")?)
            .canonicalize()?;
    ensure!(evidence.starts_with(&base), "Own evidence only");
    let handle = AppHandle::open(
        OpenOptions {
            home,
            helper_directory: PathBuf::from(
                std::env::var_os("KILOGRAM_CS_TEST_IMAGE_ROOT").context("Images")?,
            ),
            relay: None,
            qualification: false,
        },
        Arc::new(|| {}),
    )?;
    let mut app = AccountDesktopApp::shell(Some(handle), None, Arc::new(AtomicBool::new(false)));
    let result = (|| -> Result<Vec<serde_json::Value>> {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut view = loop {
            if let Some(view) = app.handle.as_ref().and_then(AppHandle::view)
                && view.lifecycle == Lifecycle::Ready
                && view.contacts.iter().any(|c| c.conversations.len() == 2)
            {
                break view;
            }
            ensure!(Instant::now() < deadline, "Actual account readiness");
            std::thread::sleep(Duration::from_millis(10));
        };
        // Clone current presentation only. No controlled observation is sent
        // to the worker or persisted as permission/route/send authority.
        view.network_waiting = false;
        let contact = &mut view.contacts[0];
        contact.setup = kilogram_cli::peer_app::ContactSetup::LocalReady;
        let primary = contact.conversations[0].choice.key();
        let secondary = contact.conversations[1].choice.key();
        ensure!(primary != secondary, "Two actual context bindings required");
        let c = &mut contact.conversations[0];
        c.installed = true;
        c.permission_current = true;
        c.permission_expires = None;
        c.queue_ready = true;
        c.connected = true;
        c.route = Some("direct".into());
        c.observed_at = Some(Instant::now());
        let c = &mut contact.conversations[1];
        // Exercise the archived header on the second exact Owner binding.
        // This is a presentation observation, like the routes below.
        c.previous = true;
        c.installed = true;
        c.permission_current = true;
        c.permission_expires = None;
        c.queue_ready = true;
        c.connected = true;
        c.route = Some("relay".into());
        c.observed_at = None;
        let ctx = egui::Context::default();
        let mut rows = Vec::new();
        let mut check =
            |view: &AccountView, key: &str, wanted: &str, forbidden: &str| -> Result<()> {
                let actual = render(&mut app, &ctx, view, key);
                let expected_kind = if key == secondary {
                    "Прежняя личная переписка"
                } else if view.contacts[0].conversations[0].scoped {
                    "Контекстная переписка"
                } else {
                    "Личная переписка"
                };
                ensure!(
                    actual.iter().any(|t| t == &format!("{expected_kind} · {wanted}")),
                    "Selected chat header missing {wanted:?}: {actual:?}"
                );
                ensure!(
                    !actual.iter().any(|t| t.ends_with(&format!(" · {forbidden}"))),
                    "Other context/draft claim rendered in selected chat"
                );
                rows.push(serde_json::json!({"selected":key,"expected":wanted,"rendered":actual}));
                Ok(())
            };
        check(
            &view,
            &primary,
            "Можно писать · Напрямую",
            "Можно писать · Через ретранслятор",
        )?;
        check(
            &view,
            &secondary,
            "Проверяю готовность переписки…",
            "Можно писать · Напрямую",
        )?;
        view.contacts[0].conversations[1].observed_at = Some(Instant::now());
        view.contacts[0].conversations[1].installed = false;
        check(
            &view,
            &secondary,
            "Подготавливаю локальную переписку; текст остаётся в черновике.",
            "Можно писать · Напрямую",
        )?;
        view.contacts[0].conversations[1].installed = true;
        check(
            &view,
            &secondary,
            "Можно писать · Через ретранслятор",
            "Можно писать · Напрямую",
        )?;
        view.contacts[0].conversations[1].connected = false;
        check(
            &view,
            &secondary,
            "Можно отправлять в очередь. Связь с собеседником пока не установлена.",
            "Можно писать · Напрямую",
        )?;
        view.contacts[0].conversations[1].permission_expires = Some(1);
        check(
            &view,
            &secondary,
            "Разрешение истекло. История доступна локально.",
            "Разрешение истекло. История и черновик сохранены.",
        )?;
        check(
            &view,
            &primary,
            "Можно писать · Напрямую",
            "Разрешение истекло. История доступна локально.",
        )?;
        Ok(rows)
    })();
    app.handle.as_ref().context("Handle")?.begin_close();
    let deadline = Instant::now() + Duration::from_secs(60);
    let cleanup = loop {
        if let Some(report) = app.handle.as_mut().context("Handle")?.poll_closed() {
            println!(
                "CONTACT_STATUS_RENDER_CLOSE clean={} forced={} empty={}",
                report.clean(),
                report.forced,
                report.empty_owned_job
            );
            break if report.clean() {
                Ok(())
            } else {
                Err(anyhow::anyhow!("Actual render fixture cleanup incomplete"))
            };
        }
        if Instant::now() >= deadline {
            break Err(anyhow::anyhow!("Actual render fixture cleanup timeout"));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if let Err(e) = &result {
        eprintln!("Primary render fixture: {e:#}");
    }
    if let Err(e) = &cleanup {
        eprintln!("Separate render fixture cleanup: {e:#}");
    }
    let rows = result?;
    cleanup?;
    std::fs::write(
        evidence.join("actual-context-status-render.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "passed":true,"actual_egui_chat":true,"actual_owner_bindings":true,"controlled_view_observations":true,
            "physical_network":false,"GPU":false,"OS_input":false,"cases":rows
        }))?,
    )?;
    Ok(())
}
