use super::*;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Activity {
    pub input: Option<Instant>,
    sent: Option<(usize, Instant)>,
    pub remote: std::collections::BTreeMap<String, Instant>,
    notification: Option<Instant>,
}

fn should_notify(active: bool, idle: Option<Duration>) -> bool {
    !active || idle.is_none_or(|t| t > Duration::from_secs(5))
}

impl Messenger {
    pub fn publish_typing(&mut self, id: usize, active: bool) {
        if !self.live.ready() || self.chats[id].scope.is_empty() {
            return;
        }
        if active {
            if self.presence.sent.is_some_and(|(previous, at)| {
                previous == id && at.elapsed() < Duration::from_secs(2)
            }) {
                return;
            }
            self.presence.sent = Some((id, Instant::now()));
        } else if self.presence.sent.take().is_none_or(|(old, _)| old != id) {
            return;
        }
        self.ask(json!({"op":"typing","scope":self.chats[id].scope,"view":self.live.view,"active":active}),Wait::Typing);
    }
    pub fn is_typing(&self, scope: &str) -> bool {
        self.presence
            .remote
            .get(scope)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
    }
    pub fn observe_typing(&mut self, msg: &Value, w: &mut Window, cx: &mut Cx) {
        let Some(scope) = msg["scope"].as_str() else {
            return;
        };
        if msg["active"] != true {
            self.presence.remote.remove(scope);
            return;
        }
        let at = Instant::now();
        if self
            .presence
            .remote
            .get(scope)
            .is_some_and(|old| old.elapsed() < Duration::from_millis(500))
        {
            return;
        }
        let scope = scope.to_owned();
        self.presence.remote.insert(scope.clone(), at);
        cx.spawn_in(w, async move |owner, cx| {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            let _ = owner.update(cx, |s, cx| {
                if s.presence.remote.get(&scope) == Some(&at) {
                    s.presence.remote.remove(&scope);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn notify_message(&mut self, msg: &Value, w: &Window) {
        if let Some(scope) = msg["scope"].as_str() {
            self.presence.remote.remove(scope);
        }
        if !should_notify(
            w.is_window_active(),
            self.presence.input.map(|t| t.elapsed()),
        ) {
            return;
        }
        // Group bursts. Never copy sender names or message contents to the lock screen.
        if self
            .presence
            .notification
            .is_some_and(|t| t.elapsed() < Duration::from_secs(4))
        {
            return;
        }
        self.presence.notification = Some(Instant::now());
        let _ = media::helper("notify", &[], &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, should_notify};
    #[test]
    fn inactive_or_more_than_five_seconds_idle() {
        assert!(should_notify(false, Some(Duration::ZERO)));
        assert!(should_notify(true, None));
        assert!(!should_notify(true, Some(Duration::from_secs(5))));
        assert!(should_notify(true, Some(Duration::from_millis(5001))));
    }
}
