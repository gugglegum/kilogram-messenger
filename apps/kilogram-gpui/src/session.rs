use super::*;
use std::collections::BTreeMap;
use worker::{Port, Start};

#[derive(PartialEq)]
pub enum Flow {
    Account,
    Setup,
    Starting,
    Ready,
    Pair,
    Offer(String),
    Joining(Option<String>),
    CallingBack,
    Compare(String),
    Waiting(String),
    Saving,
    Closing,
    Failed,
}

pub enum Wait {
    Profile,
    SaveProfile,
    Typing,
    Quick(WeakEntity<notices::Notices>),
    Attach,
    Download,
    Inspect(String, bool),
    Ports,
    Init,
    Pair,
    Cards,
    Pin,
    Contact,
    Delete(usize),
    Select(usize),
    Leave,
    Read(usize, u64, u64),
    Park(Option<usize>, bool, Option<(usize, f32)>),
    Sent(usize, String, String),
    Status(usize, String, String),
    Page(u64, Option<(usize, f32)>, bool, usize),
    Search(u64, String),
}

pub struct Live {
    pub path: Option<std::path::PathBuf>,
    pub flow: Flow,
    pub error: Option<String>,
    pub fields: [Entity<InputState>; 3],
    pub nearby: bool,
    pub paths: BTreeMap<String, String>,
    pub address: String,
    pub block: bool,
    pub view: u64,
    pub loading: bool,
    pub reading: bool,
    pub scanning: bool,
    pub search_epoch: u64,
    pub before_search: Option<(usize, String, f32)>,
    pub pending: Option<String>,
    pub copied: bool,
    serial: u64,
    requests: BTreeMap<u64, Wait>,
    pub(super) port: Option<Port>,
    generation: u64,
    refresh: bool,
    open_next: Option<String>,
    tail: bool,
    close_after: bool,
}

fn num(v: &Value) -> usize {
    v.as_u64().unwrap_or_default() as usize
}
fn string(v: &Value) -> String {
    v.as_str().unwrap_or_default().into()
}

impl Live {
    pub fn new(w: &mut Window, cx: &mut Cx) -> Self {
        let path = worker::profile();
        let fields = [
            "Ответ на приглашение",
            "Приглашение",
            "Имя собеседника на этом ПК",
        ]
        .map(|hint| cx.new(|cx| InputState::new(w, cx).placeholder(hint)));
        Self {
            fields,
            path,
            flow: Flow::Setup,
            view: 0,
            port: None,
            requests: Default::default(),
            nearby: false,
            paths: BTreeMap::new(),
            error: None,
            address: String::new(),
            block: false,
            serial: 0,
            loading: false,
            reading: false,
            scanning: false,
            search_epoch: 0,
            before_search: None,
            pending: None,
            copied: false,
            generation: 0,
            refresh: false,
            open_next: None,
            tail: false,
            close_after: false,
        }
    }
    pub fn ready(&self) -> bool {
        self.flow == Flow::Ready
    }
    pub fn busy(&self) -> bool {
        self.block
    }
    fn stopping(&self) -> bool {
        matches!(self.flow, Flow::Saving | Flow::Closing)
    }
}

fn display_time(time: &Value) -> (String, String) {
    let Ok(t) = jiff::Timestamp::from_second(time.as_i64().unwrap_or_default()) else {
        return Default::default();
    };
    let z = t.to_zoned(jiff::tz::TimeZone::system());
    let today = jiff::Zoned::now().date();
    let date = if z.date() == today {
        "Сегодня".into()
    } else if z.date().tomorrow().ok() == Some(today) {
        "Вчера".into()
    } else {
        z.strftime("%d.%m.%Y").to_string()
    };
    (date, z.strftime("%H:%M").to_string())
}

fn message(item: &Value, stamp: &Value, mine: bool, done: bool, times: &Value) -> story::Message {
    let (day, time) = display_time(stamp);
    story::Message {
        state: if !mine {
            State::Incoming
        } else if done {
            State::Delivered
        } else {
            State::Waiting
        },
        text: string(&item["text"]),
        number: num(&item["number"]) as u64,
        event: string(&item["event_id"]),
        time,
        day,
        times: [times[0].as_i64(), times[1].as_i64()],
    }
}

impl Messenger {
    pub fn alert(&mut self, reason: &str, cx: &mut Cx) {
        self.live.error = Some(reason.into());
        cx.notify();
    }
    pub fn launch(&mut self, mode: Start, w: &mut Window, cx: &mut Cx) {
        let Some(path) = self.live.path.clone() else {
            self.alert(
                "Откройте Kilogram.exe без параметров из распакованной папки.",
                cx,
            );
            return;
        };
        let Ok(port) = worker::launch(path, mode) else {
            self.alert("Не удалось запустить ядро мессенджера.", cx);
            return;
        };
        self.live.flow = Flow::Starting;
        self.live.error = None;
        let events = port.events.clone();
        self.live.port = Some(port);
        cx.spawn_in(w, async move |owner, cx| {
            while let Ok(event) = events.recv().await {
                if owner
                    .update_in(cx, |this, w, cx| this.event(event, w, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }
    pub fn ask(&mut self, body: Value, wait: Wait) -> bool {
        self.live.serial += 1;
        let serial = self.live.serial;
        if self.live.requests.len() < 24
            && self.live.port.as_ref().is_some_and(|p| {
                p.send
                    .try_send(json!({"op":"ui","serial":serial,"body":body}))
                    .is_ok()
            })
        {
            self.live.requests.insert(serial, wait);
            true
        } else {
            self.live.error = Some("Ядро занято. Повторите действие.".into());
            false
        }
    }
    fn cards(&mut self) {
        if self
            .live
            .requests
            .values()
            .any(|op| matches!(op, Wait::Cards))
        {
            self.live.refresh = true;
        } else {
            self.ask(json!({"op":"cards","more":false}), Wait::Cards);
        }
    }
    fn editor(&mut self, id: usize, w: &mut Window, cx: &mut Cx) {
        let input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
                .placeholder("Написать сообщение...")
        });
        self._subscriptions
            .push(cx.subscribe_in(&input, w, move |this, e, ev, w, cx| {
                if this.active != Some(id) {
                    return;
                }
                match ev {
                    InputEvent::Change => {
                        let text = e.read(cx).value().to_string();
                        if this.chats[id].draft != text {
                            this.chats[id].draft = text;
                            this.publish_typing(id, !this.chats[id].draft.is_empty());
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { shift: false, .. } => this.send(w, cx),
                    _ => {}
                }
            }));
        self.editors.push(input);
    }

    fn merge_card(&mut self, row: &Value, w: &mut Window, cx: &mut Cx) {
        let scope = string(&row["scope"]);
        let id = self
            .chats
            .iter()
            .position(|c| c.scope == scope)
            .unwrap_or_else(|| {
                let id = self.chats.len();
                self.editor(id, w, cx);
                self.chats.push(Chat {
                    scope,
                    color: [0x60b5e8, 0xec946b, 0x88bf68, 0x9d88ed, 0xe88296][id % 5],
                    ..Default::default()
                });
                id
            });
        let c = &mut self.chats[id];
        c.avatar = string(&row["profile"]["avatar"]);
        c.about = string(&row["profile"]["about"]);
        c.set_contact(row["name"].as_str().unwrap_or_default());
        let last = &row["last"];
        let incoming = num(&row["incoming"]) as u64;
        if self.active == Some(id) && incoming > c.incoming {
            self.pointer = w.mouse_position();
        }
        c.incoming = incoming;
        c.peer_read = c.peer_read.max(num(&row["peer_read"]) as u64);
        c.rank = num(&last[1]);
        c.last = last.is_array().then(|| {
            message(
                &json!({"text":last[0],"number":num(&row["total"]).saturating_sub(c.incoming as usize)}),
                &last[1],
                last[2] == true,
                last[3] == true,
                &row["times"],
            )
        });
        c.pinned = row["pinned"] == true;
        c.unread = num(&row["unread"]);
        let old = c.total;
        if old != num(&row["total"]) {
            self.live.reading = false;
        }
        c.total = num(&row["total"]);
        if self.active != Some(id) {
            c.draft = string(&row["draft"]);
            c.divider = row["divider"].as_u64().map(|n| n as usize);
            c.saved = row["anchor"]
                .as_array()
                .map(|v| (num(&v[0]), v[1].as_f64().unwrap_or(0.) as f32));
        } else if !self.live.busy() {
            if self.live.tail {
                self.live.tail = false;
                c.divider = None;
                self.searching = false;
                self.place(None, cx);
            } else if old < c.total && !self.live.loading {
                let total = c.total;
                if c.divider.is_none() {
                    c.divider = row["divider"].as_u64().map(|n| n as usize);
                }
                let following = self.slice.0.end == old && !self.searching && !self.scrolled_up();
                if following {
                    self.place(None, cx);
                } else if self.slice.0.end == old && total - old <= story::PAGE {
                    let mut next = self.slice.clone();
                    for n in old..total {
                        next.extend_tail(n, false);
                    }
                    if next.0 != self.slice.0 {
                        self.fetch(next, None, false, cx);
                    }
                }
            }
        }
    }

    pub fn bookmark(&self, cx: &App) -> Option<(usize, String, f32)> {
        if self.searching {
            return self.live.before_search.clone();
        }
        let (pos, offset) = self.anchor(cx)?;
        Some((
            pos,
            self.chats[self.active?].get(pos)?.event.clone(),
            offset,
        ))
    }
    fn park(&mut self, next: Option<usize>, close: bool, cx: &mut Cx) {
        let Some(id) = self.active else { return };
        self.publish_typing(id, false);
        let draft = self.editors[id].read(cx).value();
        if draft.len() > 32768 {
            self.alert(
                "Черновик больше 32 КиБ. Сократите его или скопируйте перед выходом.",
                cx,
            );
            return;
        }
        let anchor = self.bookmark(cx);
        let place = anchor.as_ref().map(|(pos, _, offset)| (*pos, *offset));
        let body = json!({"op":"park","scope":self.chats[id].scope,"view":self.live.view,
            "anchor":anchor,"draft":draft.to_string()});
        self.live.block = self.ask(body, Wait::Park(next, close, place));
        cx.notify();
    }
    pub fn navigate(&mut self, next: Option<usize>, cx: &mut Cx) {
        if self.active.is_some() {
            self.park(next, false, cx)
        } else {
            self.select(next, cx);
        }
    }
    fn select(&mut self, next: Option<usize>, cx: &mut Cx) {
        self.live.block = match next {
            Some(id) => self.ask(
                json!({"op":"select","scope":self.chats[id].scope}),
                Wait::Select(id),
            ),
            None => self.ask(
                json!({"op":"leave_view","view":self.live.view}),
                Wait::Leave,
            ),
        };
        cx.notify();
    }
    fn selected(&mut self, next: Option<usize>, answer: &Value, w: &mut Window, cx: &mut Cx) {
        self.live.view = num(&answer["view"]) as u64;
        self.live.generation += 1;
        self.live.search_epoch += 1;
        self.live.before_search = None;
        self.live.reading = false;
        self.live.loading = false;
        self.live.tail = false;
        self.searching = false;
        self.results.clear();
        self.epoch += 1;
        if let Some(id) = self.active.take() {
            self.chats[id].reset_activity();
            self.chats[id].rows.clear();
        }
        self.active = next;
        self.slice = Slice::default();
        self.feed.reset(0);
        if let Some(id) = next {
            let draft = string(&answer["draft"]);
            self.editors[id].update(cx, |input, cx| input.set_value(draft.clone(), w, cx));
            let c = &mut self.chats[id];
            c.draft = draft;
            let at = c.saved.or(c.divider.map(|n| (n.saturating_sub(2), 0.)));
            self.place(at, cx);
            self.filter
                .update(cx, |input, cx| input.set_value("", w, cx));
        }
        self.focus_input(w, cx);
    }
    pub fn place(&mut self, at: Option<(usize, f32)>, cx: &mut Cx) {
        let Some(id) = self.active else { return };
        let len = self.chats[id].len();
        let at = at.filter(|(n, _)| *n < len);
        self.fetch(
            at.map_or_else(|| Slice::tail(len), |(n, _)| Slice::around(len, n)),
            at,
            true,
            cx,
        )
    }
    pub fn fetch(&mut self, page: Slice, at: Option<(usize, f32)>, reset: bool, cx: &mut Cx) {
        let Some(id) = self.active else { return };
        self.live.generation += 1;
        // The visible prefix is immutable apart from explicitly delivered rows.
        // On live append load just the new suffix and trim at the left edge.
        let first = page.0.start;
        let old = &self.slice.0;
        let start = if first >= old.start && first < old.end && page.0.end > old.end && at.is_none()
        {
            old.end
        } else {
            first
        };
        let body = json!({"op":"page","scope":self.chats[id].scope,"view":self.live.view,
            "start":start,"limit":(page.0.end-start).max(1)});
        self.live.loading = self.ask(body, Wait::Page(self.live.generation, at, reset, first));
        cx.notify();
    }
    pub fn scan(&mut self, query: String, end: usize) {
        let Some(id) = self.active else { return };
        let start = end.saturating_sub(story::PAGE);
        self.live.scanning = self.ask(
            json!({"op":"page","scope":self.chats[id].scope,"view":self.live.view,
            "start":start,"limit":end-start,"query":query}),
            Wait::Search(self.live.search_epoch, query),
        );
    }
    fn stop(&mut self, cx: &mut Cx) {
        if let Some(p) = &self.live.port
            && p.send.try_send(json!({"op":"finish"})).is_ok()
        {
            self.live.flow = Flow::Saving;
        } else {
            self.alert("Не удалось завершить сеанс. Повторите закрытие.", cx);
        }
        cx.notify();
    }
    pub fn closing(&mut self, _w: &mut Window, cx: &mut Cx) -> bool {
        self.hide_notifications(cx);
        if self.live.port.is_none() {
            return true;
        }
        if self.live.stopping() {
            return false;
        }
        if self.live.busy() {
            self.live.close_after = true;
        } else if self.active.is_some() {
            self.park(None, true, cx);
        } else {
            self.stop(cx);
        }
        false
    }

    fn event(&mut self, mut msg: Value, w: &mut Window, cx: &mut Cx) {
        match msg["event"].as_str().unwrap_or_default(){
            "disconnected"=>{self.live.port=None; self.live.paths.clear();}
            "exit"=>{
                self.live.port=None;
                self.live.paths.clear();
                if msg["success"]==true && self.live.stopping() {
                    w.remove_window();return;
                }
                let message=match self.live.flow{
                    Flow::Starting if msg["profile_in_use"]==true=>"Этот профиль уже открыт в другом окне Kilogram. Перейдите к нему или закройте его перед повторным запуском.",
                    Flow::Starting=>"Не удалось открыть профиль. Проверьте доступ к папке Data и убедитесь, что вошли в Windows под прежней учётной записью.",
                    Flow::Saving=>"Ядро не подтвердило сохранение. После повторного запуска проверьте историю.",
                    Flow::Closing=>"Переписка сохранена. При завершении сеанса произошла ошибка.",
                    _=>"Соединение с ядром прервано. Откройте Kilogram заново и проверьте историю перед повторной отправкой.",
                };
                self.live.flow=if self.live.flow==Flow::Starting && self.live.path.as_ref().is_some_and(|p|!p.exists()){Flow::Setup}else{Flow::Failed};
                self.alert(message,cx);
            }
            "closing_connections" if self.live.flow==Flow::Saving=>self.live.flow=Flow::Closing,
            _ if self.live.stopping()=>return,
            "opened"=>{
                self.ports=Default::default();
                self.ports.internet=msg["mode"]=="internet";
                self.live.nearby=msg["mode"]=="nearby";
                self.live.address=match msg["mode"].as_str(){
                    Some("nearby")=>"Домашняя сеть · напрямую".into(),
                    Some("offline")=>"Нет подключения к домашней сети".into(),
                    Some("internet")=>String::new(),
                    Some("local")=>"Только этот компьютер".into(),
                    _=>"Тестовый профиль локальной сети".into(),
                };
                self.live.flow=Flow::Ready;
                if self.account.creating {
                    self.save_account(cx);
                } else {
                    self.ask(json!({"op":"get_profile"}),Wait::Profile);
                }
                self.ask(json!({"op":"waiting"}),Wait::Init);
                self.cards();
            }
            "result"=>{
                let Some(wait)=self.live.requests.remove(&(num(&msg["serial"]) as u64)) else{return};
                let answer=msg["response"].take();
                self.reply(wait,answer,w,cx);
                if self.live.close_after && !self.live.busy(){
                    self.live.close_after=false;
                    self.closing(w,cx);
                }
            }
            "path" | "connecting" | "unavailable"=>{
                let scope=string(&msg["scope"]);
                if msg["event"]=="unavailable" { self.presence.remote.remove(&scope); }
                let kind=if msg["event"]=="path"{string(&msg["kind"])}else{string(&msg["event"])};
                if self.live.paths.get(&scope)==Some(&kind){return}
                self.live.paths.insert(scope,kind);
            }
            "port_mapping"=>self.ports.receive(&msg),
            "incoming"=>{
                self.notify_message(&msg,w,cx);
                self.cards();
            }
            "typing"=>self.observe_typing(&msg,w,cx),
            "file_saved"|"file_paused"|"file_cached"|"transfer"|"file_failed"=>self.file_event(&msg,w,cx),
            "peer_read"=>{
                if let Some(c)=self.chats.iter_mut().find(|c|msg["scope"]==c.scope){
                    let through=num(&msg["through"]) as u64;
                    c.observe(c.peer_read.saturating_add(1), through, true, msg["observed"].as_i64());
                    c.peer_read=c.peer_read.max(through);
                }
            }
            "buffered"=>{
                if let Some(c)=self.chats.iter_mut().find(|c|msg["scope"]==c.scope){
                    let n=num(&msg["number"]) as u64;
                    c.observe(n, n, false, msg["observed"].as_i64());
                    c.buffered=c.buffered.max(n);
                }
            }
            "delivered"=>{
                if let Some(c)=self.chats.iter_mut().find(|c|msg["scope"]==c.scope){
                    let (first,last)=(num(&msg["first"]) as u64,num(&msg["last"]) as u64);
                    c.observe(first,last,false,msg["observed"].as_i64());
                    c.delivered(first,last);
                }
                self.cards();
            }
            "compare"=>{
                self.live.flow=Flow::Compare(string(&msg["code"]));
                self.live.error=None;
                self.account.remote=msg["profile"].clone();
                self.live.fields[2].update(cx,|field,cx|{
                    field.set_value(string(&msg["profile"]["name"]),w,cx);
                    field.focus(w,cx);
                });
            }
            "expired"=>{
                self.live.flow=Flow::Pair;
                self.alert("Срок приглашения истёк. Создайте новое.",cx);
            }
            "join_failed"=>{
                self.live.flow=Flow::Pair;
                self.alert(if self.live.nearby {"Не удалось связаться напрямую. Убедитесь, что оба ПК в одной сети. При новом знакомстве передайте ответ на приглашение."} else {"Соединение не установлено. Проверьте сеть и убедитесь, что второй клиент открыт."},cx);
            }
            "paired"=>{
                let scope=string(&msg["scope"]);
                if self.live.pending.as_ref()==Some(&scope){
                    self.live.pending=None;
                    if matches!(self.live.flow,Flow::Waiting(_)) {
                        self.live.flow=Flow::Ready;
                        self.live.open_next=Some(scope);
                    }
                }
                self.cards();
            }
            "error"=>self.alert("Не удалось обновить хранилище. Проверьте свободное место и откройте профиль заново.",cx),
            _=>{}
        }
        cx.notify();
    }

    fn removed_chat(&mut self, id: usize, w: &mut Window, cx: &mut Cx) {
        let scope = &self.chats[id].scope;
        if self.transfer.as_ref().is_some_and(|t| t.0 == *scope) {
            self.transfer = None;
        }
        self.presence.remote.remove(scope);
        self.live.paths.remove(scope);
        if self.live.open_next.as_ref() == Some(scope) {
            self.live.open_next = None;
        }
        if self.active == Some(id) {
            self.selected(None, &Value::Null, w, cx);
            self.return_to = None;
            self.live.scanning = false;
            self.search
                .update(cx, |field, cx| field.set_value("", w, cx));
        }
        // Keep indices stable for the other editors, callbacks and in-flight
        // requests. Empty scopes are never listed or reused in this session.
        self.chats[id] = Chat::default();
        self.editors[id] = cx.new(|cx| TextareaState::new(w, cx));
        self.close_contact(w, cx);
    }

    fn reply(&mut self, wait: Wait, a: Value, w: &mut Window, cx: &mut Cx) {
        if matches!(wait, Wait::Page(g, ..) if g != self.live.generation)
            || matches!(wait, Wait::Search(e, _) if e != self.live.search_epoch)
        {
            return;
        }
        if let Wait::Inspect(key, preview) = wait {
            self.inspected(&a, key, preview, w, cx);
            return;
        }
        if let Wait::Quick(popup) = wait {
            let sent = a["event"] == "sent";
            let _ = popup.update(cx, |v, cx| v.result(sent, cx));
            if sent {
                self.cards();
            } else {
                self.alert("Не удалось отправить быстрый ответ.", cx);
            }
            return;
        }
        if matches!(wait, Wait::Ports) {
            self.ports.receive(&a);
            return;
        }
        if matches!(
            wait,
            Wait::SaveProfile
                | Wait::Attach
                | Wait::Park(..)
                | Wait::Select(_)
                | Wait::Leave
                | Wait::Sent(..)
                | Wait::Status(..)
                | Wait::Contact
                | Wait::Delete(_)
                | Wait::Pair
        ) {
            self.live.block = false;
        }
        let kind = a["event"].as_str().unwrap_or_default();
        if kind == "error" {
            self.live.close_after = false;
            let reason = match wait {
                Wait::Typing => return,
                Wait::Download => {
                    "Не удалось получить файл. Проверьте соединение и дождитесь завершения другой загрузки."
                }
                Wait::Attach => {
                    "Не удалось прикрепить файл. Выберите доступный непустой файл до 512 МиБ."
                }
                Wait::SaveProfile => {
                    self.live.flow = Flow::Account;
                    "Проверьте имя, описание и фотографию профиля."
                }
                Wait::Sent(id, text, key) => {
                    self.live.block = self.ask(
                        json!({"op":"status","scope":self.chats[id].scope,"request":key}),
                        Wait::Status(id, text, key),
                    );
                    return;
                }
                Wait::Status(..) => {
                    if a["reason"] != "no durable result" {
                        self.live.flow = Flow::Failed;
                        "Результат отправки неизвестен. Перезапустите клиент и проверьте историю."
                    } else {
                        "Отправка отклонена. Текст остался в поле ввода."
                    }
                }
                Wait::Park(..) => "Не удалось сохранить черновик или позицию. Переход отменён.",
                Wait::Contact => "Не удалось изменить контакт. Проверьте имя и повторите действие.",
                Wait::Delete(id) if a["reason"] == "unknown deletion" => {
                    self.removed_chat(id, w, cx);
                    self.active = None;
                    self.live.flow = Flow::Failed;
                    "Не удалось подтвердить удаление. Перезапустите Kilogram и проверьте список чатов."
                }
                Wait::Delete(_) => {
                    "Не удалось удалить переписку. Проверьте свободное место и повторите действие."
                }
                Wait::Read(..) => {
                    // A newer arrival can invalidate the boundary while the
                    // command is in flight. Its next page rearms visibility.
                    return;
                }
                Wait::Pair => match a["reason"].as_str() {
                    Some("already known") => "Этот контакт уже добавлен.",
                    Some("address not permitted") => {
                        "Приглашение несовместимо с этим профилем. Проверьте версию приложения на обоих устройствах."
                    }
                    Some("expired invitation") => {
                        "Срок приглашения истёк или часы устройств не совпадают."
                    }
                    Some("no suitable local network") => {
                        "Подключите Wi-Fi или Ethernet и откройте профиль заново."
                    }
                    Some("wrong invitation" | "invalid return code") => {
                        "Этот ответ не подходит. Проверьте приглашение или создайте новое."
                    }
                    Some("invalid alias") => "Введите имя до 48 знаков.",
                    _ => {
                        "Не удалось продолжить. Проверьте приглашение и убедитесь, что оба клиента открыты."
                    }
                },
                Wait::Page(..) => {
                    self.live.loading = false;
                    "Не удалось прочитать страницу переписки."
                }
                Wait::Search(..) => {
                    self.live.scanning = false;
                    "Не удалось прочитать результаты поиска."
                }
                _ => "Команда не выполнена. Проверьте профиль и повторите действие.",
            };
            self.alert(reason, cx);
            return;
        }
        match wait {
            Wait::Download => self.file_event(&a, w, cx),
            Wait::Attach => {
                self.live.tail = true;
                self.cards();
            }
            Wait::Profile | Wait::SaveProfile => {
                self.account.creating = false;
                self.account.saved = a;
                if matches!(wait, Wait::SaveProfile) {
                    self.live.flow = Flow::Ready;
                    self.focus_input(w, cx);
                }
            }
            Wait::Init => {
                if let Some(s) = a["pending"][0][0].as_str() {
                    self.live.pending = Some(s.into());
                    self.live.flow = Flow::Waiting(s.into());
                }
            }
            Wait::Pair => {
                self.live.error = None;
                match kind {
                    "invitation" => self.live.flow = Flow::Offer(string(&a["ticket"])),
                    "joining" => {
                        self.live.flow = Flow::Joining(a["response"].as_str().map(String::from))
                    }
                    "updated" if matches!(self.live.flow, Flow::Offer(_)) => {
                        self.live.flow = Flow::CallingBack
                    }
                    "confirmed" => {
                        let s = string(&a["scope"]);
                        self.live.pending = Some(s.clone());
                        self.live.flow = Flow::Waiting(s);
                    }
                    "cancelled" => {
                        self.live.pending = None;
                        self.live.flow = Flow::Ready;
                        self.focus_input(w, cx);
                    }
                    _ => {}
                }
            }
            Wait::Cards => {
                let rows = a["rows"].as_array().unwrap();
                for row in rows {
                    self.merge_card(row, w, cx);
                }
                if rows.len() == 32 {
                    self.ask(json!({"op":"cards","more":true}), Wait::Cards);
                    return;
                }
                if std::mem::take(&mut self.live.refresh) {
                    self.cards();
                }
                if self.live.ready() && !self.live.busy() {
                    let next = self
                        .live
                        .open_next
                        .as_ref()
                        .and_then(|s| self.chats.iter().position(|c| c.scope == *s));
                    if next.is_some() {
                        self.live.open_next = None;
                        self.navigate(next, cx);
                    }
                }
            }
            Wait::Pin => self.cards(),
            Wait::Contact => {
                self.close_contact(w, cx);
                self.cards();
            }
            Wait::Delete(id) => {
                self.removed_chat(id, w, cx);
                self.cards();
            }
            Wait::Park(next, close, place) => {
                if let Some(id) = self.active {
                    self.chats[id].saved = place;
                    if self.chats[id].unread == 0 {
                        self.chats[id].divider = None;
                    }
                }
                if close {
                    self.stop(cx);
                } else {
                    self.select(next, cx);
                    self.cards();
                }
            }
            Wait::Select(id) => self.selected(Some(id), &a, w, cx),
            Wait::Leave => self.selected(None, &a, w, cx),
            Wait::Read(id, view, number) => {
                if self.active == Some(id) && self.live.view == view {
                    self.live.reading = false;
                    self.chats[id].read_to(number);
                }
            }
            Wait::Sent(id, text, key) | Wait::Status(id, text, key) => {
                if kind != "sent" || a["request"] != key || a["scope"] != self.chats[id].scope {
                    return;
                }
                if self.editors[id].read(cx).value().as_ref() == text.as_str() {
                    self.editors[id].update(cx, |e, cx| e.set_value("", w, cx));
                    self.chats[id].draft.clear();
                }
                self.live.error = None;
                self.live.tail = true;
                self.focus_input(w, cx);
                self.cards();
            }
            Wait::Page(gen_id, at, reset, first) if gen_id == self.live.generation => {
                self.live.loading = false;
                self.live.reading = false;
                let Some(id) = self.active else { return };
                let c = &mut self.chats[id];
                let start = num(&a["start"]);
                let rows = a["rows"].as_array().unwrap();
                if start == first {
                    c.rows.clear();
                } else {
                    c.rows.drain(..first - c.start);
                }
                c.start = first;
                c.rows.extend(rows.iter().map(|r| {
                    message(
                        &r["item"],
                        &r["time"],
                        r["mine"] == true,
                        r["done"] == true,
                        &r["times"],
                    )
                }));
                let page = Slice(first..start + rows.len());
                let behind = reset && at.is_none() && page.0.end < c.total;
                if reset {
                    self.slice = page;
                    self.reset_page(at, cx);
                } else {
                    self.splice(page, cx);
                }
                self.load_previews();
                if behind {
                    self.place(None, cx);
                }
            }
            Wait::Search(serial, q) if self.searching && serial == self.live.search_epoch => {
                let first = self.results.is_empty();
                self.results
                    .extend(a["rows"].as_array().unwrap().iter().rev().map(num));
                if first && !self.results.is_empty() {
                    self.place(Some((self.results[0].saturating_sub(2), 0.)), cx);
                }
                let start = num(&a["start"]);
                self.results.truncate(500);
                if start > 0 && self.results.len() < 500 {
                    self.scan(q, start);
                } else {
                    self.live.scanning = false;
                }
            }
            _ => {}
        }
    }
}
