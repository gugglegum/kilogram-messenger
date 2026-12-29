#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

mod account;
mod actions;
mod contacts;
mod layout;
mod media;
mod notices;
mod paint;
mod ports;
mod presence;
mod session;
mod setup;
mod story;
mod thread;
mod viewer;
mod worker;
use serde_json::{Value, json};
use session::{Flow, Live, Wait};

use gpui::{prelude::*, *};
use gpui_component::{
    Root, Theme, ThemeMode,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    label::Label,
    scroll::ScrollableElement as _,
};
use paint::*;
use story::{Chat, Slice, State};

type Cx<'a> = Context<'a, Messenger>;

#[derive(Clone, Copy, PartialEq)]
enum Popup {
    Ports,
    Main,
    Chat,
    Emoji,
    Message(usize, Point<Pixels>),
    Contact(usize, Point<Pixels>),
    ContactDialog(usize, bool),
}

struct Messenger {
    chats: Vec<Chat>,
    active: Option<usize>,
    dark: bool,
    account: account::Account,
    presence: presence::Activity,
    previews: media::Cache,
    transfer: Option<(String, usize, usize)>,
    live: Live,
    ports: ports::Ports,
    popup: Option<Popup>,
    contact_name: Entity<InputState>,
    contact_focus: FocusHandle,
    filter: Entity<InputState>,
    editors: Vec<Entity<TextareaState>>,
    search: Entity<InputState>,
    searching: bool,
    results: Vec<usize>,
    cursor: usize,
    return_to: Option<(usize, f32)>,
    feed: ListState,
    slice: Slice,
    epoch: u64,

    sidebar: ScrollHandle,
    sidebar_width: Option<Pixels>,
    resizing: bool,
    pointer: Point<Pixels>,
    _subscriptions: Vec<Subscription>,
}

impl Messenger {
    fn new(window: &mut Window, cx: &mut Cx) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Поиск"));
        let contact_name = cx.new(|cx| InputState::new(window, cx).placeholder("Имя контакта"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Поиск по сообщениям"));
        let mut subscriptions = vec![
            cx.subscribe_in(&contact_name, window, |this, _, ev, w, cx| {
                if matches!(ev, InputEvent::PressEnter { .. })
                    && matches!(this.popup, Some(Popup::ContactDialog(_, false)))
                {
                    this.save_contact(w, cx);
                }
            }),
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
                this.pointer = window.mouse_position();
                if !window.is_window_active() {
                    if !matches!(this.popup, Some(Popup::ContactDialog(..) | Popup::Ports)) {
                        this.popup = None;
                    }
                    if let Some(id) = this.active {
                        this.chats[id].reset_activity();
                    }
                }
                cx.notify()
            }),
        ];
        let feed = ListState::new(0, ListAlignment::Bottom, px(400.));
        let handle = window.window_handle();
        let owner = cx.weak_entity();
        // Native editor bindings run before capture_key_down. Intercept
        // just history navigation for this window, leaving text entry alone.
        subscriptions.push(cx.intercept_keystrokes(move |event, window, cx| {
            let key = &event.keystroke;
            let m = &key.modifiers;
            if handle != window.window_handle() {
                return;
            }
            let _ = owner.update(cx, |this, cx| this.chat_activity(window, cx));
            if !m.control
                && !m.shift
                && !m.alt
                && !m.platform
                && matches!(
                    key.key.as_str(),
                    "end" | "home" | "pageup" | "pagedown" | "up" | "down"
                )
            {
                let _ = owner.update(cx, |this, cx| this.history_key(key, window, cx));
            }
        }));
        let mut app = Self {
            chats: vec![],
            contact_name,
            contact_focus: cx.focus_handle(),
            filter,
            editors: vec![],
            search,
            feed,
            active: None,
            dark: account::dark(),
            account: account::Account::new(window, cx),
            presence: presence::Activity {
                left: account::left_corner(),
                ..Default::default()
            },
            previews: Default::default(),
            transfer: None,
            live: Live::new(window, cx),
            ports: Default::default(),
            popup: None,
            searching: false,
            results: vec![],
            cursor: 0,
            slice: Slice::default(),
            epoch: 0,

            return_to: None,
            sidebar: ScrollHandle::new(),
            sidebar_width: None,
            resizing: false,
            pointer: window.mouse_position(),
            _subscriptions: subscriptions,
        };
        let owner = cx.weak_entity();
        window.on_window_should_close(cx, move |w, cx| {
            owner
                .update(cx, |this, cx| this.closing(w, cx))
                .unwrap_or(true)
        });
        if app.live.path.as_ref().is_some_and(|p| p.exists()) {
            app.launch(worker::Start::Resume, window, cx);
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
        Theme::change(
            if account::dark() {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            None,
            cx,
        );
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1090.), px(744.)), cx);
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Kilogram".into()),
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
