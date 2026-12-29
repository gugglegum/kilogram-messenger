use super::*;
use std::borrow::Cow;

pub struct Art;
impl AssetSource for Art {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes: &'static [u8] = match path {
            "coast.svg" => include_bytes!("../art/coast.svg"),
            _ => return gpui_kit_assets::AllAssets.load(path),
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }
    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit_assets::AllAssets.list(path)
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub panel: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub line: Hsla,
    pub field: Hsla,
    pub hover: Hsla,
    pub active: Hsla,
    pub accent: Hsla,
    pub sent: Hsla,
    pub received: Hsla,
    pub stamp: Hsla,
    pub wall: Background,
    pub pattern: Hsla,
    pub chip: Hsla,
}
impl Palette {
    pub fn new(dark: bool) -> Self {
        let col = |l, d| Hsla::from(rgb(if dark { d } else { l }));
        Self {
            panel: col(0xffffff, 0x17212b),
            text: col(0x15191d, 0xf2f6fa),
            muted: col(0x788996, 0x869daf),
            line: col(0xe4e9ec, 0x0f1922),
            field: col(0xf1f3f5, 0x242f3d),
            hover: col(0xf1f5f8, 0x202c38),
            active: col(0x419fd9, 0x2b5278),
            accent: col(0x278aca, 0x69b9f1),
            sent: col(0xefffde, 0x2b5278),
            received: col(0xffffff, 0x213040),
            stamp: col(0x54a34b, 0x86c8f5),
            chip: rgba(if dark { 0x2b475de0 } else { 0x507e8899 }).into(),
            wall: linear_gradient(
                150.,
                linear_color_stop(col(0xb7d9de, 0x0c1822), 0.),
                linear_color_stop(col(0xd6e8cd, 0x122637), 1.),
            ),
            pattern: rgba(if dark { 0x70a7c51c } else { 0x397d862b }).into(),
        }
    }
}

pub fn icon(name: &str, size: f32, color: Hsla) -> Svg {
    svg()
        .path(format!("icons/{name}.svg"))
        .size(px(size))
        .text_color(color)
        .flex_shrink_0()
}
pub fn message_time(
    m: &story::Message,
    status: Option<story::StatusMark>,
    token: usize,
    sidebar: bool,
    color: Hsla,
) -> impl IntoElement + use<> {
    // Both the clock text and its icon share one hit target. Format only on hover.
    let times = m.times;
    strip()
        .id((status.map_or("stamp", |s| s.icon), token))
        .flex_shrink_0()
        .gap(px(3.))
        .text_size(px(if sidebar { 12.5 } else { 11.5 }))
        .line_height(px(15.))
        .when(!sidebar, |s| s.text_color(color))
        .when_some(status, move |s, mark| {
            s.aria_label(mark.hint)
                .tooltip(move |w, cx| {
                    let zone = jiff::tz::TimeZone::system();
                    let hint = story::Message::status_hint(times, mark, |seconds| {
                        let time = jiff::Timestamp::from_second(seconds).ok()?;
                        Some(
                            time.to_zoned(zone.clone())
                                .strftime("%d.%m.%Y %H:%M:%S")
                                .to_string(),
                        )
                    });
                    gpui_component::tooltip::Tooltip::new(hint).build(w, cx)
                })
                .when(sidebar, |s| s.child(icon(mark.icon, 16., color)))
        })
        .child(m.time.clone())
        .when_some(status.filter(|_| !sidebar), |s, mark| {
            s.child(icon(mark.icon, 15., color))
        })
}
pub fn strip() -> Div {
    div().flex().flex_row().items_center().min_w_0()
}
pub fn column() -> Div {
    div().flex().flex_col().min_w_0().min_h_0()
}
pub fn avatar(c: &Chat, d: f32, _background: Hsla) -> Div {
    let tint = rgb(c.color);
    let mut disk = strip()
        .justify_center()
        .rounded_full()
        .overflow_hidden()
        .size_full()
        .bg(linear_gradient(
            165.,
            linear_color_stop(tint, 0.),
            linear_color_stop(
                rgb(((c.color & 0xfefefe) >> 1) + ((c.color & 0xfcfcfc) >> 2)),
                1.,
            ),
        ));
    if let Some(photo) = account::photo(&c.avatar) {
        disk = disk.child(img(photo).size_full().rounded_full());
    } else {
        let initials = c
            .name
            .split_whitespace()
            .filter_map(|s| s.chars().next())
            .take(2)
            .flat_map(char::to_uppercase)
            .collect::<String>();
        disk = disk
            .text_color(rgb(0xffffff))
            .text_size(px(d * 0.36))
            .font_weight(FontWeight::MEDIUM)
            .child(initials);
    }
    div().relative().flex_shrink_0().size(px(d)).child(disk)
}

pub fn backdrop(window: &Window, p: Palette) -> Div {
    let size = window.viewport_size();
    let mut bg = div().absolute().inset_0().overflow_hidden().bg(p.wall);
    for y in 0..(f32::from(size.height) / 320.).ceil() as i32 {
        for x in 0..(f32::from(size.width) / 360.).ceil() as i32 {
            bg = bg.child(
                svg()
                    .path("coast.svg")
                    .absolute()
                    .top(px(320. * y as f32))
                    .left(px(360. * x as f32))
                    .w(px(360.))
                    .h(px(320.))
                    .text_color(p.pattern),
            );
        }
    }
    bg
}
