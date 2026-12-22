//! A bounded Port for an already-running desktop. No OS calls or durable history writes.
use super::{AppHandle, Port};
use crate::ordered_dialog::runtime2::notifications::{
    self as wire, Request, Response, SessionKey, Ticket,
};
use anyhow::{Result, ensure};
use kilogram_runtime_ipc::account3::Client3;
use kilogram_state::indexed_dialog::{notifications as state, reading};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(250);
const RPC_TIMEOUT: Duration = Duration::from_millis(700);
const COALESCE: Duration = Duration::from_millis(500);
const PER_CONVERSATION: Duration = Duration::from_secs(5);
const RATE_WINDOW: Duration = Duration::from_secs(10);
const FRESH_VISIBILITY: Duration = Duration::from_millis(250);
const ADAPTER_BOUND: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Availability {
    #[default]
    Unregistered,
    Available,
    Blocked,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    Skipped,
    Blocked,
    Unknown,
}

#[derive(Clone, Default)]
pub struct View {
    pub preferences: Option<state::Preferences>,
    pub busy: bool,
    pub availability: Availability,
    pub attempted: Option<Outcome>,
    pub card: Option<(u64, wire::Card)>,
    pub refused: bool,
    pub settings_refused: bool,
    pub navigation_pending: bool,
}

pub struct Delivery {
    pub token: String,
    pub sound: bool,
    pub expires: Instant,
    generation: u64,
    session: SessionKey,
    candidate: Ticket,
}

#[cfg(debug_assertions)]
impl Delivery {
    pub fn qualification_event(&self) -> [u8; 32] {
        self.candidate.event
    }
}

enum Navigation {
    Open { token: String, generation: u64 },
    Refresh { event: [u8; 32], generation: u64 },
    Close { event: [u8; 32] },
}

struct Work {
    session: SessionKey,
    token: String,
}

struct Visible {
    observed: Instant,
    target: reading::Target,
    events: Vec<[u8; 32]>,
}

#[derive(Default)]
enum Adapter {
    #[default]
    Dormant,
    Starting(Instant),
    Ready,
    Showing(Instant),
    Failed,
    Stopped,
}

#[cfg(debug_assertions)]
#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FixtureReply {
    Open,
    Settings,
}

#[derive(Default)]
pub(super) struct NotificationPort {
    view: View,
    update: Option<state::Update>,
    navigation: Option<Navigation>,
    visible: Option<Visible>,
    foreground_at: Option<Instant>,
    delivery: Option<Delivery>,
    discard: Option<Work>,
    adapter: Adapter,
    suspended: bool,
    generation: u64,
    navigation_generation: u64,
    #[cfg(debug_assertions)]
    fixture_hold: Option<FixtureReply>,
    #[cfg(debug_assertions)]
    fixture_entered: Option<FixtureReply>,
}

impl NotificationPort {
    fn adapter_live(&self) -> bool {
        matches!(self.adapter, Adapter::Ready | Adapter::Showing(_))
    }

    fn fail_adapter(&mut self, attempted: Option<Outcome>) {
        self.adapter = Adapter::Failed;
        self.invalidate();
        self.foreground_at = None;
        self.view.availability = Availability::Failed;
        if attempted.is_some() {
            self.view.attempted = attempted;
        }
    }

    fn expire_adapter(&mut self, now: Instant) -> bool {
        let attempted = match self.adapter {
            Adapter::Starting(deadline) if now >= deadline => None,
            Adapter::Showing(deadline) if now >= deadline => Some(Outcome::Unknown),
            _ => return false,
        };
        self.fail_adapter(attempted);
        true
    }

    fn invalidate(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.delivery = None;
        self.view.card = None;
        self.navigation = None;
        self.view.navigation_pending = false;
    }

    fn is_visible(&self, candidate: Ticket, now: Instant) -> bool {
        self.visible.as_ref().is_some_and(|visible| {
            now.saturating_duration_since(visible.observed) <= FRESH_VISIBILITY
                && candidate.target == visible.target
                && visible.events.contains(&candidate.event)
        })
    }
}

impl AppHandle {
    pub fn notifications(&self) -> Option<View> {
        self.port
            .notifications
            .try_lock()
            .ok()
            .map(|state| state.view.clone())
    }

    pub fn notification_worker(&self) -> WorkerPort {
        WorkerPort(self.port.clone())
    }

    #[cfg(debug_assertions)]
    pub fn hold_notification_reply(&self, hold: Option<FixtureReply>) -> bool {
        let Ok(mut state) = self.port.notifications.lock() else { return false };
        state.fixture_hold = hold;
        if hold.is_some() {
            state.fixture_entered = None;
        }
        true
    }

    #[cfg(debug_assertions)]
    pub fn held_notification_reply(&self) -> Option<FixtureReply> {
        self.port.notifications.lock().ok()?.fixture_entered
    }

    pub fn notification_settings(&self, update: state::Update) -> Result<()> {
        let mut port = self
            .port
            .notifications
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Notifications busy"))?;
        ensure!(
            !port.view.busy
                && port
                    .view
                    .preferences
                    .as_ref()
                    .is_some_and(|prefs| prefs.revision == update.revision),
            "Notification preferences changed"
        );
        port.invalidate();
        port.view.settings_refused = false;
        port.view.busy = true;
        port.update = Some(update);
        Ok(())
    }

    pub fn notification_visibility(&self, observation: Option<(reading::Target, Vec<[u8; 32]>)>) {
        if let Ok(mut state) = self.port.notifications.lock() {
            state.visible = observation.map(|(target, mut events)| {
                events.truncate(64);
                Visible {
                    observed: Instant::now(),
                    target,
                    events,
                }
            });
        }
    }

    pub fn notification_open(&self, token: String, generation: u64) -> Result<()> {
        ensure!(
            wire::parse_token(&token).is_some(),
            "Invalid notification token"
        );
        let mut state = self
            .port
            .notifications
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Notifications busy"))?;
        state.expire_adapter(Instant::now());
        ensure!(
            state.adapter_live()
                && !state.suspended
                && state
                    .view
                    .preferences
                    .as_ref()
                    .is_some_and(|prefs| prefs.enabled)
                && !state.view.busy
                && !state.view.navigation_pending
                && state.navigation.is_none()
                && state.view.card.is_none(),
            "Notification view busy"
        );
        state.view.refused = false;
        state.view.navigation_pending = true;
        state.navigation = Some(Navigation::Open { token, generation });
        Ok(())
    }

    pub fn notification_refresh(&self, event: [u8; 32], generation: u64) {
        if let Ok(mut state) = self.port.notifications.try_lock()
            && !state.view.navigation_pending
            && state.navigation.is_none()
            && state
                .view
                .card
                .as_ref()
                .is_some_and(|(_, card)| card.event == event)
        {
            state.view.card = None;
            state.view.navigation_pending = true;
            state.navigation = Some(Navigation::Refresh { event, generation });
        }
    }

    pub fn notification_close_card(&self) {
        if let Ok(mut state) = self.port.notifications.lock() {
            state.navigation_generation = state.navigation_generation.saturating_add(1);
            state.navigation = state
                .view
                .card
                .take()
                .map(|(_, card)| Navigation::Close { event: card.event });
            state.view.navigation_pending = false;
            state.view.refused = false;
        }
    }
}

/// Can deliver attempts but cannot operate the profile or its shutdown.
pub struct WorkerPort(Arc<Port>);

impl WorkerPort {
    pub fn start(&self) {
        if let Ok(mut state) = self.0.notifications.lock() {
            if matches!(state.adapter, Adapter::Dormant) {
                state.adapter = Adapter::Starting(Instant::now() + ADAPTER_BOUND);
            }
        }
    }

    fn check(&self, predicate: impl FnOnce(&Adapter) -> bool) -> bool {
        let Ok(mut state) = self.0.notifications.lock() else { return false };
        let changed = state.expire_adapter(Instant::now());
        let accepted = predicate(&state.adapter);
        drop(state);
        if changed {
            (self.0.repaint)();
        }
        accepted
    }

    pub fn starting(&self) -> bool {
        self.check(|phase| matches!(phase, Adapter::Starting(_)))
    }

    pub fn live(&self) -> bool {
        self.check(|phase| matches!(phase, Adapter::Ready | Adapter::Showing(_)))
    }

    pub fn ready(&self) -> bool {
        let Ok(mut state) = self.0.notifications.lock() else { return false };
        let expired = state.expire_adapter(Instant::now());
        let accepted = matches!(state.adapter, Adapter::Starting(_));
        if accepted {
            state.adapter = Adapter::Ready;
            state.view.availability = Availability::Available;
        }
        drop(state);
        if expired || accepted {
            (self.0.repaint)();
        }
        accepted
    }

    pub fn failed(&self) {
        if let Ok(mut state) = self.0.notifications.lock()
            && matches!(state.adapter, Adapter::Dormant | Adapter::Starting(_))
        {
            state.fail_adapter(None);
        }
        (self.0.repaint)();
    }

    pub fn stop(&self) {
        if let Ok(mut state) = self.0.notifications.lock()
            && !matches!(state.adapter, Adapter::Stopped)
        {
            if !matches!(state.adapter, Adapter::Failed) {
                state.view.availability = Availability::Unregistered;
            }
            state.adapter = Adapter::Stopped;
            state.invalidate();
            state.foreground_at = None;
        }
        (self.0.repaint)();
    }

    pub fn observe_focus(&self, native_foreground: bool) {
        if let Ok(mut state) = self.0.notifications.try_lock() {
            state.foreground_at = native_foreground.then(Instant::now);
        }
    }

    pub fn delivery(&self) -> Option<Delivery> {
        let mut state = self.0.notifications.try_lock().ok()?;
        if !matches!(state.adapter, Adapter::Ready) {
            return None;
        }
        let delivery = state.delivery.take()?;
        state.adapter = Adapter::Showing(Instant::now() + ADAPTER_BOUND);
        Some(delivery)
    }

    pub fn can_show(&self, delivery: &Delivery, native_foreground: bool) -> bool {
        self.0.notifications.try_lock().is_ok_and(|state| {
            let now = Instant::now();
            now < delivery.expires
                && delivery.generation == state.generation
                && matches!(state.adapter, Adapter::Showing(deadline) if now < deadline)
                && !state.suspended
                && !state.view.busy
                && state
                    .view
                    .preferences
                    .as_ref()
                    .is_some_and(|prefs| prefs.enabled)
                && !(native_foreground && state.is_visible(delivery.candidate, now))
        })
    }

    pub fn finish(&self, delivery: Delivery, outcome: Outcome) {
        if let Ok(mut state) = self.0.notifications.lock() {
            state.expire_adapter(Instant::now());
            let returning = matches!(state.adapter, Adapter::Showing(_));
            if returning {
                state.adapter = Adapter::Ready;
            }
            if returning && delivery.generation == state.generation {
                state.view.attempted = Some(outcome);
                state.view.availability = match outcome {
                    Outcome::Blocked => Availability::Blocked,
                    Outcome::Unknown => Availability::Failed,
                    Outcome::Accepted => Availability::Available,
                    Outcome::Skipped => state.view.availability,
                };
                if matches!(outcome, Outcome::Skipped | Outcome::Blocked) {
                    state.discard = Some(Work {
                        session: delivery.session,
                        token: delivery.token,
                    });
                }
            }
        }
        (self.0.repaint)();
    }
}

struct Candidate {
    ticket: Ticket,
    expires: Instant,
}

struct Window {
    target: reading::Target,
    ready: Instant,
    latest: VecDeque<Candidate>,
}

#[derive(Default)]
struct Schedule {
    windows: VecDeque<Window>,
    attempts: VecDeque<(reading::Target, Instant)>,
}

impl Schedule {
    fn push(&mut self, ticket: Ticket, sent: Instant) {
        let expires = sent + Duration::from_millis(ticket.remaining_ms.min(5000));
        let now = Instant::now();
        if expires <= now {
            return;
        }
        if let Some(window) = self
            .windows
            .iter_mut()
            .find(|window| window.target == ticket.target)
        {
            if window.latest.len() == 2 {
                window.latest.pop_front();
            }
            window.latest.push_back(Candidate { ticket, expires });
        } else {
            if self.windows.len() == 12 {
                self.windows.pop_front();
            }
            self.windows.push_back(Window {
                target: ticket.target,
                ready: now + COALESCE,
                latest: VecDeque::from([Candidate { ticket, expires }]),
            });
        }
        while self
            .windows
            .iter()
            .map(|window| window.latest.len())
            .sum::<usize>()
            > 16
        {
            if let Some(first) = self.windows.front_mut() {
                first.latest.pop_front();
                if first.latest.is_empty() {
                    self.windows.pop_front();
                }
            }
        }
    }

    fn next(&mut self, port: &NotificationPort, now: Instant) -> Option<Candidate> {
        self.attempts
            .retain(|(_, attempted)| now.saturating_duration_since(*attempted) < RATE_WINDOW);
        while self
            .windows
            .front()
            .is_some_and(|window| window.ready <= now)
        {
            let window = self.windows.pop_front()?;
            if self.attempts.len() >= 4
                || self.attempts.iter().any(|(target, when)| {
                    *target == window.target
                        && now.saturating_duration_since(*when) < PER_CONVERSATION
                })
            {
                continue;
            }
            let foreground = port
                .foreground_at
                .is_some_and(|at| now.saturating_duration_since(at) < FRESH_VISIBILITY);
            if let Some(candidate) = window
                .latest
                .into_iter()
                .rev()
                .find(|c| c.expires > now && !(foreground && port.is_visible(c.ticket, now)))
            {
                self.attempts.push_back((window.target, now));
                return Some(candidate);
            }
        }
        None
    }
}

async fn request(client: &Client3, request: Request) -> Result<Response> {
    let response = tokio::time::timeout(
        RPC_TIMEOUT,
        client.command(serde_json::json!({"op":"notifications", "request":request})),
    )
    .await??;
    Ok(serde_json::from_value(response)?)
}

#[cfg(debug_assertions)]
async fn hold_reply(port: &Port, kind: FixtureReply) -> bool {
    let active = port.notifications.lock().is_ok_and(|mut state| {
        if state.fixture_hold != Some(kind) {
            return false;
        }
        state.fixture_entered = Some(kind);
        true
    });
    if active {
        (port.repaint)();
        let until = Instant::now() + Duration::from_secs(8);
        while Instant::now() < until && port.notifications.lock().is_ok_and(|state| state.fixture_hold == Some(kind)) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if let Ok(mut state) = port.notifications.lock() {
            state.fixture_hold = None;
        }
    }
    active
}

pub(in crate::peer_chat) async fn present(client: Client3, port: &Port, stop: &AtomicBool) {
    let mut timer = tokio::time::interval(POLL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut schedule = Schedule::default();
    let mut session = None;
    let mut nonce = [0; 16];
    if getrandom::fill(&mut nonce).is_err() {
        return;
    }
    let mut configured = false;
    let mut generation = 0;
    let mut retry_settings = Instant::now();
    while !stop.load(Ordering::Acquire) {
        timer.tick().await;
        let Ok((expired, enabled, revision, navigation_generation, update, navigation, discard)) =
            port.notifications.lock().map(|mut state| {
                (
                    state.expire_adapter(Instant::now()),
                    state.adapter_live()
                        && !state.suspended
                        && !state.view.busy
                        && state
                            .view
                            .preferences
                            .as_ref()
                            .is_some_and(|prefs| prefs.enabled),
                    state.generation,
                    state.navigation_generation,
                    state.update.take(),
                    state.navigation.take(),
                    state.discard.take(),
                )
            })
        else {
            break;
        };
        if expired {
            (port.repaint)();
        }
        if generation != revision {
            generation = revision;
            schedule.windows.clear();
        }
        if let Some(update) = update {
            let mut operation = [0; 32];
            let result = if getrandom::fill(&mut operation).is_ok() {
                request(&client, Request::Update { operation, update }).await
            } else {
                Err(anyhow::anyhow!(
                    "Notification preference request unavailable"
                ))
            };
            #[cfg(debug_assertions)]
            let result = if matches!(result, Ok(Response::Preferences(_))) && hold_reply(port, FixtureReply::Settings).await {
                Err(anyhow::anyhow!("Controlled lost successful notification settings reply"))
            } else {
                result
            };
            let readback = if matches!(result, Ok(Response::Preferences(_))) {
                result
            } else {
                request(&client, Request::Preferences).await
            };
            let saved = match &readback {
                Ok(Response::Preferences(prefs))
                    if update.revision.checked_add(1) == Some(prefs.revision) =>
                {
                    match update.change {
                        state::Change::Enabled(value) => prefs.enabled == value,
                        state::Change::Sound(value) => prefs.sound == value,
                        state::Change::Mute { target, muted } => prefs.muted(target) == muted,
                    }
                }
                _ => false,
            };
            if let Ok(mut state) = port.notifications.lock() {
                state.view.busy = false;
                state.view.settings_refused = !saved;
                state.suspended = !saved;
                state.view.preferences = match readback {
                    Ok(Response::Preferences(prefs)) => Some(prefs),
                    _ => None,
                };
                configured = state.view.preferences.is_some();
            }
            if let Some(key) = session.take() {
                let _ = request(&client, Request::Detach { session: key }).await;
            }
            schedule.windows.clear();
            (port.repaint)();
            continue;
        }
        if !configured && Instant::now() >= retry_settings {
            retry_settings = Instant::now() + Duration::from_secs(2);
            if let Ok(Response::Preferences(prefs)) = request(&client, Request::Preferences).await
                && let Ok(mut state) = port.notifications.lock()
            {
                state.view.preferences = Some(prefs);
                configured = true;
                (port.repaint)();
            }
            continue;
        }
        if !enabled {
            if navigation.is_some()
                && let Ok(mut state) = port.notifications.lock()
            {
                state.view.navigation_pending = false;
                state.view.refused = true;
                (port.repaint)();
            }
            if let Some(key) = session.take() {
                let _ = request(&client, Request::Detach { session: key }).await;
            }
            schedule.windows.clear();
            continue;
        }
        let key = if let Some(key) = session {
            key
        } else {
            let Ok(Response::Attached(key)) = request(&client, Request::Attach { nonce }).await
            else {
                if navigation.is_some()
                    && let Ok(mut state) = port.notifications.lock()
                {
                    state.view.navigation_pending = false;
                    state.view.refused = true;
                    (port.repaint)();
                }
                continue;
            };
            session = Some(key);
            key
        };
        if let Some(navigation) = navigation {
            let (work, target_generation) = match navigation {
                Navigation::Open { token, generation } => (
                    Request::Open {
                        session: key,
                        token,
                    },
                    Some(generation),
                ),
                Navigation::Refresh { event, generation } => (
                    Request::Refresh {
                        session: key,
                        event,
                    },
                    Some(generation),
                ),
                Navigation::Close { event } => (
                    Request::CloseCard {
                        session: key,
                        event,
                    },
                    None,
                ),
            };
            #[cfg(debug_assertions)]
            let opening = matches!(&work, Request::Open { .. });
            let response = request(&client, work).await;
            #[cfg(debug_assertions)]
            if opening && matches!(&response, Ok(Response::Opened(_))) {
                hold_reply(port, FixtureReply::Open).await;
            }
            if let Some(target_generation) = target_generation
                && let Ok(mut state) = port.notifications.lock()
                && state.generation == revision
                && state.navigation_generation == navigation_generation
            {
                state.view.navigation_pending = false;
                state.view.card = match response {
                    Ok(Response::Opened(card)) => Some((target_generation, card)),
                    _ => None,
                };
                state.view.refused = state.view.card.is_none();
                (port.repaint)();
            }
            continue;
        }
        if let Some(work) = discard {
            let _ = request(
                &client,
                Request::DropToken {
                    session: work.session,
                    token: work.token,
                },
            )
            .await;
        }
        let started = Instant::now();
        match request(&client, Request::Take { session: key }).await {
            Ok(Response::Tickets(tickets)) if tickets.len() <= 8 => {
                for ticket in tickets {
                    schedule.push(ticket, started);
                }
            }
            _ => {
                session = None;
                configured = false;
                schedule.windows.clear();
                if let Ok(mut state) = port.notifications.lock() {
                    state.invalidate();
                    state.view.preferences = None;
                }
                let _ = request(&client, Request::Detach { session: key }).await;
                if getrandom::fill(&mut nonce).is_err() {
                    break;
                }
                continue;
            }
        }
        let candidate = port.notifications.try_lock().ok().and_then(|state| {
            if state.delivery.is_some()
                || !matches!(state.adapter, Adapter::Ready)
                || state.view.busy
                || state.generation != revision
            {
                return None;
            }
            schedule.next(&state, Instant::now())
        });
        if let Some(candidate) = candidate {
            let started = Instant::now();
            let Ok(Response::Granted(grant)) = request(
                &client,
                Request::Reserve {
                    session: key,
                    ticket: candidate.ticket.id,
                },
            )
            .await
            else {
                continue;
            };
            if let Ok(mut state) = port.notifications.lock()
                && state.generation == revision
                && matches!(state.adapter, Adapter::Ready)
                && !state.view.busy
            {
                state.delivery = Some(Delivery {
                    token: grant.token,
                    sound: grant.sound,
                    expires: candidate
                        .expires
                        .min(started + Duration::from_millis(grant.remaining_ms.min(500))),
                    generation: revision,
                    session: key,
                    candidate: candidate.ticket,
                });
            }
        }
    }
    if let Some(key) = session {
        let _ = request(&client, Request::Detach { session: key }).await;
    }
}
