//! Volatile notification admission owned by the account writer.
use super::{now, owner::Owner2};
use anyhow::{Context, Result, ensure};
use kilogram_protocol::{channels_v1::Kind, ordered_dialog_v2 as wire};
use kilogram_state::indexed_dialog::{self as db, notifications as state, reading};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, sync::atomic::Ordering, time::{Duration, Instant}};

type Id = [u8; 32];
const TAKE_LIMIT: usize = 8;
const CANDIDATE_LIMIT: usize = 64;
const TICKET_LIMIT: usize = 16;
const TOKEN_LIMIT: usize = 32;
const LEASE: Duration = Duration::from_secs(15);
const CANDIDATE_TTL: Duration = Duration::from_secs(5);
const TOKEN_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SessionKey {
    pub instance: Id,
    pub nonce: [u8; 16],
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Ticket {
    pub id: u64,
    pub target: reading::Target,
    pub event: Id,
    pub remaining_ms: u64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Grant {
    pub token: String,
    pub sound: bool,
    pub remaining_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Card {
    pub target: reading::Target,
    pub event: Id,
    pub channel: bool,
    pub projection: u64,
    pub body: Body,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Body {
    Text(String),
    File { name: String, size: u64 },
    Retracted,
}

pub fn parse_token(value: &str) -> Option<[u8; 16]> {
    let raw = value.strip_prefix("n1.")?.as_bytes();
    if raw.len() != 32 {
        return None;
    }
    let nibble = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut result = [0; 16];
    for (out, pair) in result.iter_mut().zip(raw.chunks_exact(2)) {
        *out = nibble(pair[0])? * 16 + nibble(pair[1])?;
    }
    Some(result)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Request {
    Preferences,
    Update { operation: Id, update: state::Update },
    Attach { nonce: [u8; 16] },
    Detach { session: SessionKey },
    Take { session: SessionKey },
    Reserve { session: SessionKey, ticket: u64 },
    DropToken { session: SessionKey, token: String },
    Open { session: SessionKey, token: String },
    Refresh { session: SessionKey, event: Id },
    CloseCard { session: SessionKey, event: Id },
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Response {
    Preferences(state::Preferences),
    Attached(SessionKey),
    Tickets(Vec<Ticket>),
    Granted(Grant),
    Opened(Card),
    Unavailable,
    Completed,
}

#[derive(Clone, Copy)]
struct Bound {
    ticket: u64,
    input: state::Incoming,
    direct_fence: Option<Id>,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct Notifications(Option<Attached>);

struct Attached {
    key: SessionKey,
    incarnation: Id,
    preferences: state::Preferences,
    expires: Instant,
    next: u64,
    queued: VecDeque<Bound>,
    issued: VecDeque<Bound>,
    tokens: VecDeque<([u8; 16], Bound)>,
    opened: Option<Bound>,
}

impl Attached {
    fn new(key: SessionKey, incarnation: Id, preferences: state::Preferences, now: Instant) -> Self {
        Self { key, incarnation, preferences, expires: now + LEASE, next: 0,
            queued: VecDeque::new(), issued: VecDeque::new(), tokens: VecDeque::new(), opened: None }
    }

    fn expire(&mut self, now: Instant) {
        self.queued.retain(|entry| entry.expires > now);
        self.issued.retain(|entry| entry.expires > now);
        self.tokens.retain(|(_, entry)| entry.expires > now);
    }
}

fn direct_fence(snapshot: &db::RuntimeSnapshot) -> Result<Id> {
    Ok(wire::hash(b"kg:notifications:direct/fence/v1\0", &postcard::to_allocvec(&(
        &snapshot.spec.certs, &snapshot.spec.consent, snapshot.profile.policy_generation,
    ))?))
}

impl Owner2 {
    pub(super) fn notification_effects(&mut self, effects: db::notifications::Effects, direct: Option<&db::RuntimeSnapshot>) {
        let Some(active) = self.notifications.0.as_mut() else { return };
        let now = Instant::now();
        if active.expires <= now || self.stop.load(Ordering::Acquire) || !active.preferences.enabled {
            self.notifications.0 = None;
            return;
        }
        for incoming in effects.iter() {
            if active.preferences.muted(incoming.scope.mute_target()) {
                continue;
            }
            let fence = match incoming.scope {
                state::Scope::Direct { context, .. } => {
                    let Some(snapshot) = direct.filter(|snapshot| snapshot.context_ref == Some(context)) else { continue };
                    let Ok(fence) = direct_fence(snapshot) else { continue };
                    Some(fence)
                }
                state::Scope::Room { .. } => None,
            };
            let Some(ticket) = active.next.checked_add(1) else { return };
            active.next = ticket;
            if active.queued.len() == CANDIDATE_LIMIT {
                active.queued.pop_front();
            }
            active.queued.push_back(Bound { ticket, input: incoming, direct_fence: fence, expires: now + CANDIDATE_TTL });
        }
    }

    fn notification_card(&mut self, entry: Bound) -> Result<Card> {
        let target = entry.input.scope.target();
        let point = entry.input.point;
        let event = point.event();
        let binding = self.repository.reading_summaries(&[target], Some(target))?.pop().flatten()
            .context("Notification history unavailable")?.binding;
        self.repository.reading_point(target, binding, point)?;
        let (body, channel) = match entry.input.scope {
            state::Scope::Direct { context, view } => {
                let c = self.repository.resolve_context(context)?.ordinal();
                let snapshot = self.snapshot(c)?;
                ensure!(snapshot.context_ref == Some(context) && snapshot.head.active
                    && !snapshot.scoped_advance_pending
                    && self.repository.relationship_ready(c)?
                    && self.repository.history_start(c)?.view == view
                    && Some(direct_fence(&snapshot)?) == entry.direct_fence, "Notification context changed");
                // Use the time/authority read without invalidating a transport lease on failure.
                self.current(&snapshot, now()?)?;
                let row = self.repository.history_point(c, event)?.context("Notification original missing")?;
                ensure!(row.role != snapshot.head.role && !row.revision,
                    "Notification target is not an incoming original");
                let body = if let Some(file) = row.attachment {
                    Body::File { name: file.name, size: file.size }
                } else {
                    versioned(row.text, self.direct_version_projection(c, event)?)?
                };
                (body, false)
            }
            state::Scope::Room { id, channel, leaf, device } => {
                let record = self.repository.group_record(id)?.context("Notification room missing")?;
                ensure!(record.phase == db::groups::Phase::Active && (record.kind()? == Kind::Channel) == channel
                    && record.local.as_ref().is_some_and(|local| local.data.id == leaf && local.data.peer.device == device),
                    "Notification membership changed");
                let local = record.local.as_ref().context("Notification room participation missing")?;
                ensure!(record.roster.contains(local) && self.group_self_for(&record)? == local.data.peer,
                    "Notification room authority changed");
                let (row, origin) = self.repository.group_history(id, &[event])?.pop().context("Notification original missing")?;
                ensure!(origin == db::groups::HistoryOrigin::Incoming && !row.waiting && row.event.id()? == event,
                    "Notification target is not an incoming original");
                let body = match row.event {
                    db::groups::Application::Text(signed) => {
                        versioned(signed.data.text, self.group_version_projection(&record, event, false)?)?
                    }
                    db::groups::Application::Reply(signed) => {
                        versioned(signed.data.text.body.to_owned(), self.group_version_projection(&record, event, true)?)?
                    }
                    db::groups::Application::File(_) => {
                        let (_, descriptor) = self.group_file_descriptor(id, event)?;
                        Body::File { name: descriptor.metadata.name().to_owned(), size: descriptor.metadata.size() }
                    }
                    _ => anyhow::bail!("Notification target is hidden"),
                };
                (body, channel)
            }
        };
        Ok(Card { target, event, body, channel, projection: self.repository.projection_generation() })
    }

    pub(super) fn notification_request(&mut self, instance: Id, request: Request) -> Result<Response> {
        ensure!(self.account_network_requested && !self.needs_reopen && !self.stop.load(Ordering::Acquire), "Notification owner unavailable");
        let now = Instant::now();
        if self.notifications.0.as_ref().is_some_and(|active| now >= active.expires) {
            self.notifications.0 = None;
        }
        match request {
            Request::Preferences => Ok(Response::Preferences(self.repository.notification_preferences()?)),
            Request::Update { operation, update } => {
                let previously = self.repository.notification_preferences()?;
                let generation = self.repository.generation();
                let result = self.repository.account_commit(generation, operation,
                    db::AccountOperation::NotificationPreferences(update), &mut || Ok(()));
                if self.repository.requires_reopen() {
                    self.notifications = Default::default();
                    self.needs_reopen = true;
                }
                result?;
                let preferences = self.repository.notification_preferences()?;
                if preferences != previously {
                    self.notifications = Default::default();
                }
                Ok(Response::Preferences(preferences))
            }
            Request::Attach { nonce } => {
                ensure!(nonce != [0; 16], "Notification session nonce");
                let key = SessionKey { instance, nonce };
                let preferences = self.repository.notification_preferences()?;
                if !preferences.enabled {
                    return Ok(Response::Unavailable);
                }
                if let Some(active) = self.notifications.0.as_mut() {
                    ensure!(active.key == key, "Another notification consumer is active");
                    active.expires = now + LEASE;
                } else {
                    let incarnation = self.repository.account_profile()?.incarnation;
                    self.notifications.0 = Some(Attached::new(key, incarnation, preferences, now));
                }
                Ok(Response::Attached(key))
            }
            Request::Detach { session } => {
                if session.instance == instance && self.notifications.0.as_ref().is_some_and(|active| active.key == session) {
                    self.notifications.0 = None;
                }
                Ok(Response::Completed)
            }
            Request::Take { session } => {
                let active = self.notification_session(instance, session, now)?;
                let take = TAKE_LIMIT.min(active.queued.len());
                let mut tickets = Vec::with_capacity(take);
                for entry in active.queued.drain(..take) {
                    if active.issued.len() == TICKET_LIMIT {
                        active.issued.pop_front();
                    }
                    active.issued.push_back(entry);
                    tickets.push(Ticket { id: entry.ticket, target: entry.input.scope.target(), event: entry.input.point.event(),
                        remaining_ms: entry.expires.saturating_duration_since(now).as_millis() as u64 });
                }
                Ok(Response::Tickets(tickets))
            }
            Request::Reserve { session, ticket } => {
                let active = self.notification_session(instance, session, now)?;
                let Some(index) = active.issued.iter().position(|entry| entry.ticket == ticket) else { return Ok(Response::Unavailable) };
                let entry = active.issued.remove(index).context("Notification ticket changed")?;
                if active.tokens.len() >= TOKEN_LIMIT || active.preferences.muted(entry.input.scope.mute_target()) {
                    return Ok(Response::Unavailable);
                }
                if !self.notification_card(entry).is_ok_and(|card| !matches!(card.body, Body::Retracted)) {
                    return Ok(Response::Unavailable);
                }
                let now = Instant::now();
                let remaining_ms = entry.expires.saturating_duration_since(now).as_millis().min(500) as u64;
                if remaining_ms == 0 {
                    return Ok(Response::Unavailable);
                }
                let active = self.notification_session(instance, session, now)?;
                let mut token = [0; 16];
                getrandom::fill(&mut token).map_err(|_| anyhow::anyhow!("Notification token unavailable"))?;
                if active.tokens.iter().any(|(other, _)| *other == token) {
                    return Ok(Response::Unavailable);
                }
                active.tokens.push_back((token, Bound { expires: now + TOKEN_TTL, ..entry }));
                Ok(Response::Granted(Grant { token: format!("n1.{}", super::hex(&token)), sound: active.preferences.sound,
                    remaining_ms }))
            }
            Request::DropToken { session, token } => {
                if let Some(token) = parse_token(&token) {
                    self.notification_session(instance, session, now)?.tokens.retain(|(existing, _)| *existing != token);
                }
                Ok(Response::Completed)
            }
            Request::Open { session, token } => {
                let Some(token) = parse_token(&token) else { return Ok(Response::Unavailable) };
                let active = self.notification_session(instance, session, now)?;
                let Some(index) = active.tokens.iter().position(|(existing, _)| *existing == token) else { return Ok(Response::Unavailable) };
                let (_, entry) = active.tokens.remove(index).context("Notification token changed")?;
                match self.notification_card(entry) {
                    Ok(card) => {
                        self.notification_session(instance, session, now)?.opened = Some(entry);
                        Ok(Response::Opened(card))
                    }
                    Err(_) => Ok(Response::Unavailable),
                }
            }
            Request::Refresh { session, event } => {
                let active = self.notification_session(instance, session, now)?;
                let Some(entry) = active.opened.filter(|entry| entry.input.point.event() == event && entry.expires > now)
                    else { return Ok(Response::Unavailable) };
                Ok(self.notification_card(entry).map_or(Response::Unavailable, Response::Opened))
            }
            Request::CloseCard { session, event } => {
                let active = self.notification_session(instance, session, now)?;
                if active.opened.is_some_and(|entry| entry.input.point.event() == event) {
                    active.opened = None;
                }
                Ok(Response::Completed)
            }
        }
    }

    fn notification_session(&mut self, instance: Id, session: SessionKey, now: Instant) -> Result<&mut Attached> {
        let incarnation = self.repository.notification_incarnation();
        let preferences = self.repository.notification_preferences()?;
        if self.notifications.0.as_ref().is_some_and(|active| active.preferences != preferences) {
            self.notifications.0 = None;
        }
        let active = self.notifications.0.as_mut().filter(|active| active.key == session
            && session.instance == instance && active.incarnation == incarnation && active.expires > now)
            .context("Notification session expired")?;
        active.expire(now);
        active.expires = now + LEASE;
        Ok(active)
    }
}

fn versioned(original: String, current: serde_json::Value) -> Result<Body> {
    if current["retracted"].as_bool() == Some(true) {
        return Ok(Body::Retracted);
    }
    ensure!(current["conflict"].as_bool() != Some(true), "Notification version unavailable");
    Ok(Body::Text(current["text"].as_str().map_or(original, str::to_owned)))
}


#[cfg(test)]
impl Owner2 {
    pub(super) fn keep_fixture_notification_queue(&mut self) -> Result<()> {
        let active = self.notifications.0.as_mut().context("Fixture notification session")?;
        ensure!(active.queued.len() == CANDIDATE_LIMIT, "Fixture notification queue at capacity");
        let expires = Instant::now() + CANDIDATE_TTL;
        for entry in &mut active.queued { entry.expires = expires; }
        Ok(())
    }

    pub(super) fn expire_fixture_notification(&mut self, token: &str) -> Result<()> {
        let token = parse_token(token).context("Fixture notification token")?;
        let active = self.notifications.0.as_mut().context("Fixture notification session")?;
        ensure!(active.tokens.len() == TOKEN_LIMIT, "Fixture notification pressure");
        let (_, entry) = active.tokens.iter_mut().find(|(other, _)| *other == token).context("Fixture exact token")?;
        entry.expires = Instant::now();
        Ok(())
    }
}
