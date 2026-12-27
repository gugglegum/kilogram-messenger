//! Window of the locally ordered transcript. No generated messages.
use std::ops::Range;

pub const PAGE: usize = 40;
const WINDOW: usize = PAGE * 4;
pub const LIMIT: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Incoming,
    Waiting,
    Delivered,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StatusMark {
    pub icon: &'static str,
    pub hint: &'static str,
}

const QUEUED: StatusMark = StatusMark {
    icon: "clock",
    hint: "Ожидает доставки",
};
const DELIVERED: StatusMark = StatusMark {
    icon: "check",
    hint: "Доставлено",
};
const READ: StatusMark = StatusMark {
    icon: "check-check",
    hint: "Прочитано",
};

#[derive(Clone, Debug)]
pub struct Message {
    pub text: String,
    pub time: String,
    pub day: String,
    pub state: State,
    pub event: String,
    pub number: u64,
}
impl Message {
    pub fn mine(&self) -> bool {
        self.state != State::Incoming
    }
}

#[derive(Default)]
pub struct Chat {
    pub scope: String,
    pub name: String,
    pub color: u32,
    pub pinned: bool,
    pub draft: String,
    pub unread: usize,
    pub incoming: u64,
    // Input only applies to messages already known at the time of the gesture.
    pub(crate) activity_through: u64,
    // Volatile, per-conversation acknowledgement of an ordered push.
    pub buffered: u64,
    pub peer_read: u64,
    pub rank: usize,
    pub last: Option<Message>,
    pub saved: Option<(usize, f32)>,
    pub divider: Option<usize>,
    pub total: usize,
    pub start: usize,
    pub rows: Vec<Message>,
}
impl Chat {
    pub fn len(&self) -> usize {
        self.total
    }
    pub fn get(&self, n: usize) -> Option<&Message> {
        self.rows.get(n.checked_sub(self.start)?)
    }
    pub fn preview(&self) -> String {
        if self.draft.is_empty() {
            self.last
                .as_ref()
                .map(|m| line(&m.text))
                .unwrap_or_default()
        } else {
            line(&self.draft)
        }
    }
    pub fn status_mark(&self, m: &Message) -> Option<StatusMark> {
        match m.state {
            State::Incoming => None,
            _ if m.number > 0 && m.number <= self.peer_read => Some(READ),
            State::Delivered => Some(DELIVERED),
            State::Waiting if m.number > 0 && m.number <= self.buffered => Some(DELIVERED),
            State::Waiting => Some(QUEUED),
        }
    }
    pub fn unread_incoming(&self, m: &Message) -> bool {
        !m.mine()
            && m.number <= self.incoming
            && m.number > self.incoming.saturating_sub(self.unread as u64)
    }
    pub fn note_activity(&mut self) -> bool {
        if self.unread == 0 || self.incoming <= self.activity_through {
            return false;
        }
        self.activity_through = self.incoming;
        true
    }
    pub fn reset_activity(&mut self) {
        self.activity_through = 0;
    }
    pub fn can_mark_read(&self, m: &Message) -> bool {
        m.number <= self.activity_through && self.unread_incoming(m)
    }
    pub fn read_to(&mut self, number: u64) {
        if number <= self.incoming {
            self.unread = self.unread.min((self.incoming - number) as usize);
        }
    }
    pub fn delivered(&mut self, first: u64, last: u64) {
        for m in &mut self.rows {
            if m.state == State::Waiting && (first..=last).contains(&m.number) {
                m.state = State::Delivered;
            }
        }
    }
}

pub fn line(s: &str) -> String {
    s.chars()
        .take(100)
        .collect::<String>()
        .replace(['\n', '\r'], " ")
}

/// Absolute, stable ordinals in the selected transcript. Older and newer
/// pages are spliced at opposite ends without filling a gap with live rows.
#[derive(Clone, Debug, Default)]
pub struct Slice(pub Range<usize>);
impl Slice {
    pub fn tail(len: usize) -> Self {
        Self(len.saturating_sub(PAGE * 2)..len)
    }
    pub fn around(len: usize, n: usize) -> Self {
        let end = (n + PAGE).max(2 * PAGE).min(len);
        Self(end.saturating_sub(PAGE * 2)..end)
    }
    pub fn older(&mut self) {
        self.0.start = self.0.start.saturating_sub(PAGE);
        self.0.end = self.0.end.min(self.0.start + WINDOW);
    }
    pub fn newer(&mut self, len: usize) {
        self.0.end = (self.0.end + PAGE).min(len);
        self.0.start = self.0.start.max(self.0.end.saturating_sub(WINDOW));
    }
    pub fn extend_tail(&mut self, old_len: usize, following: bool) {
        if self.0.end == old_len && (following || self.0.len() < WINDOW) {
            self.0.end += 1;
            self.0.start = self.0.start.max(self.0.end.saturating_sub(WINDOW));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Motion {
    Home,
    End,
    Scroll(i8, bool),
}

pub fn motion(key: &str, ctrl: bool, editing: bool) -> Option<Motion> {
    match key {
        "home" if !ctrl && !editing => Some(Motion::Home),
        "end" if !ctrl && !editing => Some(Motion::End),
        "pageup" | "pagedown" if !ctrl => {
            Some(Motion::Scroll(if key == "pageup" { -1 } else { 1 }, true))
        }
        "up" | "down" if !ctrl && !editing => {
            Some(Motion::Scroll(if key == "up" { -1 } else { 1 }, false))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn navigation_preserves_text_editing() {
        for key in ["home", "end", "up", "down"] {
            assert_eq!(motion(key, false, true), None);
            assert!(motion(key, false, false).is_some());
        }
        for key in ["home", "end"] {
            assert_eq!(motion(key, true, true), None);
            assert_eq!(motion(key, true, false), None);
        }
        assert_eq!(
            motion("pageup", false, false),
            Some(Motion::Scroll(-1, true))
        );
        assert_eq!(
            motion("pagedown", false, false),
            Some(Motion::Scroll(1, true))
        );
        assert_eq!(motion("up", true, false), None);
    }
    #[test]
    fn bounded_pages_never_collapse_the_gap() {
        let mut page = Slice::tail(2048);
        for _ in 0..32 {
            let at = page.0.start;
            page.older();
            assert!(page.0.contains(&at) && page.0.len() <= WINDOW);
        }
        let before = page.0.clone();
        page.extend_tail(2048, false);
        assert_eq!(page.0, before);
        for _ in 0..33 {
            page.newer(2049);
        }
        assert_eq!(page.0.end, 2049);
        assert!(page.0.len() <= WINDOW);
        page.extend_tail(2049, true);
        assert_eq!(page.0.end, 2050);
        assert_eq!(page.0.len(), WINDOW);
    }
    #[test]
    fn four_outstanding_only_two_waiting_for_delivery() {
        let c = Chat {
            peer_read: 7,
            buffered: 7,
            ..Default::default()
        };
        let marks = (6..=9)
            .map(|number| {
                c.status_mark(&Message {
                    number,
                    state: State::Waiting,
                    text: String::new(),
                    time: String::new(),
                    day: String::new(),
                    event: number.to_string(),
                })
                .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(marks, [READ, READ, QUEUED, QUEUED]);
        assert_eq!(QUEUED.hint, "Ожидает доставки");
    }
    #[test]
    fn input_never_marks_a_later_arrival_read() {
        let mut c = Chat::default();
        let mut row = Message {
            number: 1,
            state: State::Incoming,
            text: String::new(),
            time: String::new(),
            day: String::new(),
            event: "1".into(),
        };
        assert!(!c.note_activity());
        c.incoming = 1;
        c.unread = 1;
        assert!(!c.can_mark_read(&row));
        assert!(c.note_activity());
        assert!(!c.note_activity());
        c.incoming = 2;
        c.unread = 2;
        assert!(c.can_mark_read(&row));
        c.read_to(1);
        assert!(!c.can_mark_read(&row));
        row.number = 2;
        assert!(!c.can_mark_read(&row));
        assert!(c.note_activity());
        assert!(c.can_mark_read(&row));
        c.reset_activity();
        assert!(!c.can_mark_read(&row));
    }
    #[test]
    fn storage_and_peer_read_are_independent() {
        let row = |number, state| Message {
            number,
            state,
            text: "message".into(),
            event: number.to_string(),
            time: String::new(),
            day: String::new(),
        };
        let mut c = Chat {
            start: 170,
            total: 173,
            rows: vec![
                row(10, State::Waiting),
                row(10, State::Incoming),
                row(11, State::Waiting),
            ],
            ..Default::default()
        };
        assert_eq!(c.status_mark(&c.rows[0]), Some(QUEUED));
        c.buffered = 10;
        assert_eq!(c.status_mark(&c.rows[0]), Some(DELIVERED));
        assert_eq!(c.status_mark(&c.rows[2]), Some(QUEUED));
        c.delivered(10, 10);
        c.delivered(10, 10);
        assert_eq!(c.status_mark(&c.rows[0]), Some(DELIVERED));
        c.peer_read = 10;
        assert_eq!(c.status_mark(&c.rows[0]), Some(READ));
        assert_eq!(c.status_mark(&c.rows[1]), None);
        assert_eq!(c.status_mark(&c.rows[2]), Some(QUEUED));
        c.peer_read = 11;
        assert_eq!(c.status_mark(&c.rows[2]), Some(READ));
        assert_eq!(c.rows[2].state, State::Waiting);
        c.incoming = 12;
        c.unread = 4;
        assert!(!c.unread_incoming(&c.rows[2]));
        assert!(c.unread_incoming(&c.rows[1]));
        c.read_to(10);
        assert!(!c.unread_incoming(&c.rows[1]));
        c.read_to(9);
        c.read_to(13);
        assert_eq!(c.unread, 2);
        assert!(c.get(169).is_none() && c.get(173).is_none());
        assert_eq!(c.get(170).unwrap().state, State::Delivered);
        assert_eq!(c.get(171).unwrap().state, State::Incoming);
        assert_eq!(c.get(172).unwrap().state, State::Waiting);
    }
}
