//! Dark, keyboard-friendly media surface. Decoders read an authenticated
//! local attachment. Closing this window releases its in-process stream.
use super::*;
use kilogram_native::video::Player;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub enum Media {
    Image(Arc<Image>),
    Video(media::Blob),
}
struct Viewer {
    name: String,
    photo: Option<Arc<Image>>,
    player: Option<Player>,
    state: Option<(u64, u64, bool)>,
    start: Instant,
    focus: FocusHandle,
    zoom: f32,
    muted: bool,
    host: WeakEntity<Messenger>,
}

pub fn show(name: String, media: Media, cx: &mut Cx) {
    let bounds = Bounds::centered(None, size(px(1050.), px(720.)), cx);
    let options = WindowOptions {
        titlebar: None,
        window_bounds: Some(WindowBounds::Maximized(bounds)),
        window_min_size: Some(size(px(440.), px(280.))),
        ..Default::default()
    };
    let host = cx.weak_entity();
    let opened = cx.open_window(options, move |w, cx| {
        cx.new(|cx| {
            let focus = cx.focus_handle();
            focus.focus(w, cx);
            let (photo, player) = match media {
                Media::Image(data) => (Some(data), None),
                Media::Video(data) => {
                    let len = data.len;
                    (None, Player::open(w, data, len as u64).ok())
                }
            };
            cx.spawn_in(w, async move |view: WeakEntity<Viewer>, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                    if view
                        .update_in(cx, |v, w, cx| {
                            if v.host.upgrade().is_none() {
                                w.remove_window();
                                return;
                            }
                            if let Some(p) = v.player.as_mut() {
                                let size = w.viewport_size();
                                let scale = w.scale_factor();
                                let old = v.state;
                                v.state = p.frame(
                                    (f32::from(size.width) * scale) as i32,
                                    (f32::from(size.height) * scale) as i32,
                                    (76. * scale) as i32,
                                );
                                if v.state.is_none() && v.start.elapsed() > Duration::from_secs(8) {
                                    v.player = None;
                                    cx.notify();
                                } else if v.state != old {
                                    cx.notify();
                                }
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
            Viewer {
                name,
                photo,
                player,
                state: None,
                start: Instant::now(),
                focus,
                zoom: 1.,
                muted: false,
                host,
            }
        })
    });
    cx.spawn(async move |owner, cx| {
        if opened.await.is_err() {
            let _ = owner.update(cx, |s, cx| s.alert("Не удалось открыть просмотрщик.", cx));
        }
    })
    .detach();
}

fn stamp(ms: u64) -> String {
    let seconds = ms / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

impl Viewer {
    fn step(&mut self, by: i32) {
        if let Some(p) = &self.player {
            if let Some((at, duration, _)) = self.state {
                p.seek(at.saturating_add_signed(i64::from(by) * 5000).min(duration));
            }
        } else {
            self.zoom = (self.zoom * 1.25f32.powi(by)).clamp(0.25, 4.);
        }
    }
    fn toggle(&mut self) {
        if let Some(p) = &self.player {
            p.toggle()
        } else {
            self.zoom = 1.;
        }
    }
}
impl Render for Viewer {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = w.viewport_size();
        let control = |id: &'static str, text: &'static str| {
            div()
                .id(id)
                .px(px(13.))
                .py(px(8.))
                .cursor_pointer()
                .rounded(px(7.))
                .hover(|s| s.bg(rgb(0x384554)))
                .child(text)
        };
        let title = strip()
            .h(px(64.))
            .px(px(20.))
            .gap(px(14.))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.name.clone()),
            )
            .child(control("full", "⛶").on_click(|_, w, _| w.toggle_fullscreen()))
            .child(control("close", "✕").on_click(|_, w, _| w.remove_window()));
        let mut center = div()
            .flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .overflow_hidden();
        let mut bottom = strip()
            .flex_shrink_0()
            .px(px(18.))
            .gap(px(9.))
            .justify_center()
            .h(px(64.));
        if let Some(photo) = self.photo.clone() {
            center = center.child(
                img(photo)
                    .flex_shrink_0()
                    .object_fit(ObjectFit::Contain)
                    .w(size.width * self.zoom)
                    .h((size.height - px(128.)) * self.zoom),
            );
            bottom = bottom
                .child(control("out", "−").on_click(cx.listener(|v, _, _, cx| {
                    v.step(-1);
                    cx.notify()
                })))
                .child(
                    div()
                        .id("reset")
                        .cursor_pointer()
                        .child(format!("{:.0} %", self.zoom * 100.))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.zoom = 1.;
                            cx.notify()
                        })),
                )
                .child(control("in", "+").on_click(cx.listener(|v, _, _, cx| {
                    v.step(1);
                    cx.notify()
                })));
        } else if self.player.is_none() {
            center =
                center.child("Не удалось воспроизвести видео. Сохраните файл по стрелке в чате.");
        } else if let Some((at, duration, playing)) = self.state {
            let width = (size.width - px(340.)).max(px(64.));
            let x = (size.width - width) * 0.5;
            bottom = strip()
                .flex_shrink_0()
                .h(px(64.))
                .justify_center()
                .child(
                    strip()
                        .w(px(170.))
                        .justify_center()
                        .gap(px(8.))
                        .child(
                            control("play", if playing { "Ⅱ" } else { "▶" })
                                .on_click(cx.listener(|v, _, _, _| v.toggle())),
                        )
                        .child(stamp(at)),
                )
                .child(
                    div()
                        .id("seek")
                        .w(width)
                        .py(px(14.))
                        .cursor_pointer()
                        .child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .bg(rgb(0x61707a))
                                .rounded_full()
                                .child(
                                    div()
                                        .h_full()
                                        .bg(rgb(0x53bdf2))
                                        .rounded_full()
                                        .w(width * (at as f32 / duration.max(1) as f32).min(1.)),
                                ),
                        )
                        .on_click(cx.listener(move |v, e: &ClickEvent, _, _| {
                            if let Some(player) = v.player.as_ref() {
                                let ratio = (f32::from(e.position().x - x) / f32::from(width))
                                    .clamp(0., 1.);
                                player.seek((duration as f32 * ratio) as u64);
                            }
                        })),
                )
                .child(
                    strip()
                        .w(px(170.))
                        .justify_center()
                        .gap(px(6.))
                        .child(stamp(duration))
                        .child(
                            control(
                                "mute",
                                if self.muted {
                                    "Звук"
                                } else {
                                    "Без звука"
                                },
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.muted = !v.muted;
                                if let Some(p) = v.player.as_ref() {
                                    p.mute(v.muted)
                                }
                                cx.notify()
                            })),
                        ),
                );
        } else {
            bottom = bottom.child("Подготовка видео…");
        }
        column()
            .size_full()
            .bg(rgb(0x11161c))
            .text_color(rgb(0xffffff))
            .text_size(px(15.))
            .track_focus(&self.focus)
            .on_scroll(cx.listener(|v, e: &ScrollEvent, _, cx| {
                if v.photo.is_some() {
                    let delta = e.delta.pixel_delta(px(24.)).y;
                    if delta != px(0.) {
                        v.step(if delta > px(0.) { 1 } else { -1 });
                        cx.notify();
                    }
                }
            }))
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                match e.keystroke.key.as_str() {
                    "escape" => w.remove_window(),
                    "space" => v.toggle(),
                    "left" | "-" => v.step(-1),
                    "right" | "+" | "=" => v.step(1),
                    "f" => w.toggle_fullscreen(),
                    _ => return,
                }
                cx.notify()
            }))
            .child(title)
            .child(center)
            .child(bottom)
    }
}
