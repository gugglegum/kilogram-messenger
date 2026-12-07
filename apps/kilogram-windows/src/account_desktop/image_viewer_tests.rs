use super::*;
use std::sync::mpsc;

fn shown(serial: u64, event: u8, navigation: u64) -> Shown {
    Shown {
        serial,
        surface: Surface {
            navigation,
            search: None,
            reply: None,
            files: None,
        },
        source: Source {
            target: Target::Direct {
                relationship: [1; 32],
                context: [navigation as u8; 32],
            },
            event: [event; 32],
            object: [event; 32],
            attachment: [event; 32],
            revision: 1,
        },
        name: format!("image-{event}.png"),
        focus: None,
        direct_generation: Some(1),
        content: Content::Loading,
        zoom: None,
    }
}

fn pixels() -> ColorImage {
    ColorImage::filled([1, 1], egui::Color32::RED)
}

fn completed(serial: u64) -> Running {
    let thread = thread::spawn(|| Ok(pixels()));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !thread.is_finished() {
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    Running {
        serial,
        cancel: Arc::new(AtomicBool::new(false)),
        thread,
    }
}

#[test]
fn image_preview_stale_result_never_replaces_same_card_or_aba_selection() {
    let ctx = egui::Context::default();
    let (release, blocked) = mpsc::channel();
    let mut viewer = ImageViewer {
        shown: Some(shown(1, 7, 1)),
        running: Some(Running {
            serial: 1,
            cancel: Arc::new(AtomicBool::new(false)),
            thread: thread::spawn(move || {
                blocked
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(|_| Problem::Unavailable)?;
                Ok(pixels())
            }),
        }),
        ..Default::default()
    };
    viewer.close(&ctx, 1, false);
    viewer.poll(&ctx);
    assert!(viewer.covered(1) && viewer.running());
    // Controlled renderer state at the point where a later caption is visible.
    viewer.shown = Some(shown(2, 9, 2));
    viewer.close(&ctx, 2, false);
    viewer.shown = Some(shown(3, 7, 1));
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while viewer.running() {
        assert!(Instant::now() < deadline);
        viewer.poll(&ctx);
        thread::yield_now();
    }
    let current = viewer.shown.as_ref().unwrap();
    assert_eq!(current.serial, 3);
    assert_eq!(current.name, "image-7.png");
    assert!(matches!(current.content, Content::Loading));

    // A prior same-card result is rejected even if its cancel flag was unset.
    viewer.running = Some(completed(2));
    viewer.poll(&ctx);
    assert!(matches!(
        viewer.shown.as_ref().unwrap().content,
        Content::Loading
    ));
    viewer.running = Some(completed(3));
    viewer.poll(&ctx);
    assert!(matches!(
        viewer.shown.as_ref().unwrap().content,
        Content::Pixels(_)
    ));
}
