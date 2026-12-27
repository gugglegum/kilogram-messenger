#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod actions;
mod layout;
mod paint;
mod story;
mod thread;

use gpui::{prelude::*, *};
use gpui_component::{
    Root, Theme, ThemeMode,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    label::Label,
    message_scroller::{MessageScroller, MessageScrollerState},
};
use paint::*;
use story::{Chat, Slice, State};

type Cx<'a> = Context<'a, Messenger>;

#[derive(Clone, Copy, PartialEq)]
enum Popup {
    Main,
    Chat,
    Emoji,
    Message(usize, Point<Pixels>),
    Contact(usize, Point<Pixels>),
}

struct Messenger {
    chats: Vec<Chat>,
    active: Option<usize>,
    dark: bool,
    offline: bool,
    popup: Option<Popup>,
    filter: Entity<InputState>,
    editors: Vec<Entity<TextareaState>>,
    search: Entity<InputState>,
    searching: bool,
    results: Vec<usize>,
    cursor: usize,
    return_to: Option<(usize, f32)>,
    feed: Entity<MessageScrollerState>,
    slice: Slice,
    epoch: u64,
    tick: usize,
    sidebar: ScrollHandle,
    sidebar_width: Option<Pixels>,
    resizing: bool,
    _subscriptions: Vec<Subscription>,
}

impl Messenger {
    fn new(window: &mut Window, cx: &mut Cx) -> Self {
        let chats = story::contacts();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Поиск"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Поиск по сообщениям"));
        let mut subscriptions = vec![
            cx.subscribe_in(&filter, window, |this, _, ev, window, cx| match ev {
                InputEvent::Change => {
                    this.sidebar.set_offset(Point::default());
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    if let Some(&id) = this.filtered(cx).first() {
                        this.open(Some(id), window, cx)
                    }
                }
                _ => {}
            }),
            cx.subscribe_in(&search, window, |this, _, ev, _, cx| {
                if !this.searching {
                    return;
                }
                match ev {
                    InputEvent::Change => this.query(cx),
                    InputEvent::PressEnter { shift, .. } => this.cycle_result(*shift, cx),
                    _ => {}
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.popup = None;
                }
                cx.notify()
            }),
        ];
        // Independent inputs keep undo history, caret and composition local.
        let editors = (0..chats.len())
            .map(|id| {
                let editor = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .auto_grow(1, 6)
                        .submit_on_enter(true)
                        .placeholder("Написать сообщение...")
                });
                subscriptions.push(cx.subscribe_in(
                    &editor,
                    window,
                    move |this, e, ev, window, cx| match ev {
                        InputEvent::Change => {
                            this.chats[id].draft = e.read(cx).value().to_string();
                            cx.notify();
                        }
                        InputEvent::PressEnter { shift: false, .. } if this.active == Some(id) => {
                            this.send(window, cx)
                        }
                        _ => {}
                    },
                ));
                editor
            })
            .collect();
        let feed =
            cx.new(|cx| MessageScrollerState::new(0, cx).with_alignment(ListAlignment::Bottom));
        subscriptions.push(cx.observe(&feed, |_, _, cx| cx.notify()));
        let mut app = Self {
            chats,
            filter,
            editors,
            search,
            feed,
            active: None,
            dark: false,
            offline: false,
            popup: None,
            searching: false,
            results: vec![],
            cursor: 0,
            slice: Slice::default(),
            epoch: 0,
            tick: 0,
            return_to: None,
            sidebar: ScrollHandle::new(),
            sidebar_width: None,
            resizing: false,
            _subscriptions: subscriptions,
        };
        if !narrow(window) {
            app.open(Some(0), window, cx);
        }
        app
    }
}

fn narrow(window: &Window) -> bool {
    window.viewport_size().width < px(720.)
}

fn main() {
    gpui_platform::application().with_assets(Art).run(|cx| {
        gpui_component::init(cx);
        Theme::change(ThemeMode::Light, None, cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1090.), px(744.)), cx);
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Kilogram — демоверсия".into()),
                ..Default::default()
            }),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(340.), px(380.))),
            ..Default::default()
        };
        let opened = cx.open_window(options, |window, cx| {
            let screen = cx.new(|cx| Messenger::new(window, cx));
            cx.new(|cx| Root::new(screen, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(error) = opened.await {
                eprintln!("Не удалось открыть Kilogram — {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}
