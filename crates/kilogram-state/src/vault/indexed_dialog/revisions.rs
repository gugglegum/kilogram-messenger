//! Small authenticated indexes over immutable revision sources.
use super::*;
use kilogram_protocol::{group_files_v1::LeafIdentity, groups_v1 as group, revisions_v1 as wire};
use serde::{Deserialize, Serialize};

pub type Members = group::Limited<LeafIdentity, { group::MEMBERS }>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Location {
    Contact(u8),
    Group(Id),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RosterTag {
    pub audience: kilogram_protocol::channels_v1::Audience,
    pub members: Members,
}

impl RosterTag {
    pub fn from_roster(revision: Id, roster: &group::Roster) -> Result<Self> {
        let audience = kilogram_protocol::channels_v1::Audience::new(revision, roster)
            .map_err(|_| Error::Conflict)?;
        let members = roster
            .iter()
            .map(LeafIdentity::from_leaf)
            .collect::<group::Result<Vec<_>>>()
            .map_err(|_| Error::Conflict)?;
        Ok(Self {
            audience,
            members: Members::new(members).map_err(|_| Error::Bound("revision audience"))?,
        })
    }

    pub fn contains(&self, current: &Self) -> bool {
        current
            .members
            .iter()
            .all(|member| self.members.contains(member))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub event: Id,
    pub predecessor: Id,
    pub version: u8,
    pub retracted: bool,
    pub audience: Option<RosterTag>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Conflict {
    pub predecessor: Id,
    pub version: u8,
    pub evidence: [Id; 2],
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryDisposition {
    #[default]
    Applied,
    WithdrawnByConflict,
    ConflictEvidence,
}

pub struct HistoryEntry {
    pub event: Id,
    pub predecessor: Id,
    pub version: u8,
    pub disposition: HistoryDisposition,
}

impl HistoryEntry {
    pub fn matches(&self, original: &wire::Original, revision: &wire::Revision) -> bool {
        revision.original == *original
            && revision.predecessor == self.predecessor
            && revision.version == self.version
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Chain {
    pub original: wire::Original,
    pub original_audience: Option<RosterTag>,
    nodes: group::Limited<Node, { wire::MAX_EDITS as usize + 1 }>,
    pub conflict: Option<Conflict>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Applied,
    Duplicate,
    Waiting,
    Inapplicable,
    Conflict,
}

type Waiting = group::Limited<Id, { wire::MAX_WAITING }>;

fn waiting_key(location: Location) -> Result<Key> {
    indexed(location, b"vault/revisions/waiting", [0; 32])
}

fn waiting_total_key() -> Result<Key> {
    indexed(
        Location::Group([0; 32]),
        b"vault/revisions/waiting-total",
        [0; 32],
    )
}

fn unavailable_key(location: Location, event: Id) -> Result<Key> {
    indexed(location, b"vault/revisions/unavailable", event)
}

fn unavailable_total_key(location: Location) -> Result<Key> {
    indexed(location, b"vault/revisions/unavailable-total", [0; 32])
}

fn skipped_key(id: Id, event: Id) -> Result<Key> {
    indexed(
        Location::Group(id),
        b"vault/revisions/channel-skipped",
        event,
    )
}

impl Chain {
    pub fn new(original: wire::Original, original_audience: Option<RosterTag>) -> Result<Self> {
        if original.audience != original_audience.as_ref().map(|tag| tag.audience) {
            return Err(Error::Conflict);
        }
        Ok(Self {
            original,
            original_audience,
            nodes: Default::default(),
            conflict: None,
        })
    }

    pub fn tip(&self) -> Option<&Node> {
        match self.conflict {
            Some(conflict) => self
                .nodes
                .iter()
                .find(|node| node.event == conflict.predecessor),
            None => self.nodes.last(),
        }
    }

    pub fn current(&self) -> Id {
        self.tip().map_or(self.original.event, |node| node.event)
    }

    pub fn history(&self) -> impl Iterator<Item = HistoryEntry> {
        let through = self.tip().map_or(0, |node| node.version);
        let retained = self.nodes.iter().map(move |node| HistoryEntry {
            event: node.event,
            predecessor: node.predecessor,
            version: node.version,
            disposition: if self.conflict.is_some_and(|fork| fork.evidence.contains(&node.event)) {
                HistoryDisposition::ConflictEvidence
            } else if node.version > through {
                HistoryDisposition::WithdrawnByConflict
            } else {
                HistoryDisposition::Applied
            },
        });
        let siblings = self.conflict.into_iter().flat_map(move |fork| {
            fork.evidence.into_iter().filter_map(move |event| {
                if self.nodes.iter().any(|node| node.event == event) {
                    return None;
                }
                Some(HistoryEntry {
                    event,
                    predecessor: fork.predecessor,
                    version: fork.version,
                    disposition: HistoryDisposition::ConflictEvidence,
                })
            })
        });
        retained.chain(siblings)
    }

    pub fn may_extend(&self, revision: &wire::Revision, audience: Option<&RosterTag>) -> bool {
        self.conflict.is_none()
            && self.current() == revision.predecessor
            && self.parent_allows(revision, audience) == Outcome::Applied
    }

    fn parent_allows(&self, revision: &wire::Revision, audience: Option<&RosterTag>) -> Outcome {
        if revision.check().is_err()
            || revision.original != self.original
            || revision.audience != audience.map(|tag| tag.audience)
        {
            return Outcome::Inapplicable;
        }
        let parent = if revision.predecessor == self.original.event {
            (0, false, self.original_audience.as_ref())
        } else if let Some(node) = self
            .nodes
            .iter()
            .find(|node| node.event == revision.predecessor)
        {
            (node.version, node.retracted, node.audience.as_ref())
        } else {
            return Outcome::Waiting;
        };
        let permitted = match (self.original_audience.as_ref(), parent.2, audience) {
            (None, None, None) => true,
            (Some(original), Some(previous), Some(current)) => {
                original.contains(current) && previous.contains(current)
            }
            _ => false,
        };
        if !parent.1 && parent.0.checked_add(1) == Some(revision.version) && permitted {
            Outcome::Applied
        } else {
            Outcome::Inapplicable
        }
    }

    pub fn accept(
        &mut self,
        event: Id,
        revision: &wire::Revision,
        audience: Option<RosterTag>,
    ) -> Result<Outcome> {
        if self.nodes.iter().any(|node| node.event == event)
            || self
                .conflict
                .is_some_and(|fork| fork.evidence.contains(&event))
        {
            return Ok(Outcome::Duplicate);
        }
        let admissible = self.parent_allows(revision, audience.as_ref());
        if admissible != Outcome::Applied {
            return Ok(admissible);
        }
        if let Some(sibling) = self
            .nodes
            .iter()
            .find(|node| node.predecessor == revision.predecessor)
        {
            if self
                .conflict
                .is_none_or(|old| revision.version <= old.version)
            {
                let mut evidence = [sibling.event, event];
                if let Some(old) = self
                    .conflict
                    .filter(|fork| fork.predecessor == revision.predecessor)
                {
                    let mut authenticated = [old.evidence[0], old.evidence[1], event];
                    authenticated.sort_unstable();
                    evidence = [authenticated[0], authenticated[1]];
                } else {
                    evidence.sort_unstable();
                }
                self.conflict = Some(Conflict {
                    version: revision.version,
                    predecessor: revision.predecessor,
                    evidence,
                });
            }
            return Ok(Outcome::Conflict);
        }
        if self.conflict.is_some() || self.current() != revision.predecessor {
            return Ok(Outcome::Inapplicable);
        }
        self.nodes
            .push(Node {
                event,
                predecessor: revision.predecessor,
                version: revision.version,
                retracted: revision.operation == wire::Operation::Retract,
                audience,
            })
            .map_err(|_| Error::Bound("message revisions"))?;
        Ok(Outcome::Applied)
    }
}

fn indexed(location: Location, domain: &[u8], id: Id) -> Result<Key> {
    let subject = match location {
        Location::Contact(context) => group::digest(b"contact revision scope", &[context]),
        Location::Group(group_id) => group::digest(b"group revision scope", &group_id),
    };
    let hash = group::digest(domain, &[subject.as_slice(), id.as_slice()].concat());
    Key::hash(contacts::MAX_CONTEXTS as u8, Namespace::GroupDelivery, hash)
}

fn chain_key(location: Location, original: Id) -> Result<Key> {
    indexed(location, b"vault/revisions/chain", original)
}

fn capability_key(location: Location, epoch: Id) -> Result<Key> {
    indexed(location, b"vault/revisions/required", epoch)
}

fn tag_key(id: Id, head: group::Head) -> Result<Key> {
    indexed(Location::Group(id), b"vault/revisions/roster", head.id)
}

fn decode<T: serde::de::DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<T> {
    group::decode(bytes, MAX_VALUE).map_err(|_| Error::Integrity("revision index"))
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    group::encode(value, MAX_VALUE).map_err(|_| Error::Bound("revision index"))
}

impl RuntimeRepository {
    #[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
    pub fn verification_revision_reservation(&self, context: u8, event: Id) -> Result<Option<Vec<u8>>> {
        self.read_groups(|work| work.get(indexed(Location::Contact(context), b"vault/revisions/reservation", event)?))
    }

    /// Reserve remaining shared group credit on a disposable revision fixture.
    #[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
    pub fn verification_revision_quota(&mut self, fill: bool) -> Result<()> {
        let generation = self.generation();
        let id = group::digest(b"revision shared quota fixture", &generation.to_le_bytes());
        self.store.commit_with_gate(generation, id, id, CommitInput::RevisionQuotaFixture(fill), 1024, None)?;
        Ok(())
    }

    pub fn revision_chain(&self, location: Location, original: Id) -> Result<Option<Chain>> {
        self.read_groups(|work| work.revision_chain(location, original))
    }

    pub fn direct_revision_payload(
        &self,
        context: u8,
        event: Id,
    ) -> Result<Option<wire::Revision>> {
        self.read_groups(|work| {
            let (_, heads) = work.history_view(context)?;
            match work.history_projection(context, event, &heads.view)? {
                Some((_, HistoryBody::Revision(payload) | HistoryBody::ReplyRevision(payload))) => Ok(Some(payload.revision()?)),
                _ => Ok(None),
            }
        })
    }

    pub fn direct_revision_original(
        &self,
        context: u8,
        event: Id,
    ) -> Result<Option<wire::Original>> {
        if !self.store.root.layout.supports_revisions() {
            return Ok(None);
        }
        self.read_groups(|work| work.direct_revision_original(context, event))
    }

    pub fn revisions_required(&self, location: Location, epoch: Id) -> Result<bool> {
        if !self.store.root.layout.supports_revisions() {
            return Ok(false);
        }
        self.read_groups(|work| work.revisions_required(location, epoch))
    }

    pub fn revision_roster(&self, id: Id, head: group::Head) -> Result<Option<RosterTag>> {
        self.read_groups(|work| {
            let record = work.group_record(id)?.ok_or(Error::Conflict)?;
            work.resolve_revision_roster(&record, head)
        })
    }

    pub fn revision_terminal(&self, context: u8, request: [u8; 16]) -> Result<bool> {
        self.read_groups(|work| Ok(work.terminal_revision(context, request)?.is_some()))
    }

    pub fn group_revision_repair_ready(&self, id: Id) -> Result<bool> {
        if !self.store.root.layout.supports_revisions() {
            return Ok(false);
        }
        self.read_groups(|work| {
            let record = work.group_record(id)?.ok_or(Error::Conflict)?;
            // This read-only plan sees the same authenticated dependencies as
            // the writer. Waiting alone does not advance the record revision.
            let before = work.root.roots.clone();
            work.reconcile_group_revision_dependencies(&record)?;
            Ok(work.root.roots != before)
        })
    }

    pub fn revision_counts(&self, location: Location) -> Result<(usize, u64)> {
        if !self.store.root.layout.supports_revisions() {
            return Ok((0, 0));
        }
        self.read_groups(|work| {
            Ok((
                work.waiting_revisions(location)?.len(),
                work.unavailable_total(location)?,
            ))
        })
    }

    pub fn revision_is_unavailable(&self, location: Location, event: Id) -> Result<bool> {
        self.read_groups(|work| Ok(work.get(unavailable_key(location, event)?)?.is_some()))
    }

    pub fn revision_cursor(
        &self,
        location: Location,
        original: Id,
        chain: Option<&Chain>,
        offset: usize,
    ) -> Result<Id> {
        let scope = match location {
            Location::Contact(c) => self.store.root.context_id(c)?,
            Location::Group(id) => id,
        };
        let chain = chain.filter(|chain| chain.original.event == original).ok_or(Error::InvalidCursor)?;
        // Row zero is the original. Every subsequent row comes from the same
        // bounded history iterator, including authenticated conflict evidence.
        if offset == 0 || offset > chain.history().count() {
            return Err(Error::InvalidCursor);
        }
        let mut mac = blake3::Hasher::new_keyed(&self.store.crypto.cursor);
        mac.update(b"kg:revisions:version-cursor\0");
        mac.update(&self.store.root.incarnation);
        mac.update(&[u8::from(matches!(location, Location::Group(_)))]);
        mac.update(&scope);
        mac.update(&original);
        mac.update(&[offset as u8]);
        mac.update(&encode(chain)?);
        Ok(*mac.finalize().as_bytes())
    }
}

#[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>> Work<'_, N, V> {
    pub(super) fn verification_revision_quota(&mut self, fill: bool) -> Result<()> {
        let key = indexed(Location::Group([0; 32]), b"revision shared quota fixture", [0; 32])?;
        if !self.root.layout.supports_revisions() || fill == self.get(key)?.is_some() {
            return Err(Error::Conflict);
        }
        if !fill {
            return self.remove(key);
        }
        let owner = contacts_root::ACCOUNT_OWNER;
        let charged = self.root.roots[60..64].iter().map(|root| root.used[owner] + root.reserved[owner]).sum::<u64>();
        let reserve = groups::GROUP_QUOTA.checked_sub(charged + self.value_charge(1)).ok_or(Error::Quota)?;
        self.put(key, &[1], reserve, true)
    }
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>>
    Work<'_, N, V>
{
    pub(super) fn revision_chain(
        &mut self,
        location: Location,
        original: Id,
    ) -> Result<Option<Chain>> {
        self.get(chain_key(location, original)?)?
            .as_deref()
            .map(decode)
            .transpose()
    }

    pub(super) fn revisions_required(&mut self, location: Location, epoch: Id) -> Result<bool> {
        Ok(self.get(capability_key(location, epoch)?)?.is_some())
    }

    pub(super) fn require_revisions(&mut self, location: Location, epoch: Id) -> Result<()> {
        if !self.root.layout.supports_revisions() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let key = capability_key(location, epoch)?;
        if self.get(key)?.is_none() {
            self.put(key, &[1], 0, true)?;
            self.projection_changed = true;
        }
        Ok(())
    }

    fn waiting_revisions(&mut self, location: Location) -> Result<Waiting> {
        Ok(self
            .get(waiting_key(location)?)?
            .as_deref()
            .map(decode)
            .transpose()?
            .unwrap_or_default())
    }

    fn unavailable_total(&mut self, location: Location) -> Result<u64> {
        Ok(self
            .get(unavailable_total_key(location)?)?
            .as_deref()
            .map(decode)
            .transpose()?
            .unwrap_or(0))
    }

    pub(super) fn note_channel_skip_revision_dependency(
        &mut self,
        id: Id,
        event: Id,
        prune: bool,
    ) -> Result<()> {
        let key = skipped_key(id, event)?;
        match (prune, self.get(key)?.is_some()) {
            (true, true) => self.remove(key),
            (false, false) => self.put(key, &[1], 0, true),
            _ => Ok(()),
        }
    }

    fn waiting_total(&mut self) -> Result<usize> {
        let total: u16 = self
            .get(waiting_total_key()?)?
            .as_deref()
            .map(decode)
            .transpose()?
            .unwrap_or(0);
        Ok(usize::from(total))
    }

    fn replace_waiting(&mut self, location: Location, old: usize, waiting: Waiting) -> Result<()> {
        if old == waiting.len() {
            return Ok(());
        }
        let total = self
            .waiting_total()?
            .checked_sub(old)
            .ok_or(Error::Integrity("revision wait total"))?
            .checked_add(waiting.len())
            .ok_or(Error::Quota)?;
        if total > wire::MAX_ACCOUNT_WAITING {
            return Err(Error::Quota);
        }
        self.put(waiting_total_key()?, &encode(&(total as u16))?, 0, true)?;
        let key = waiting_key(location)?;
        if waiting.is_empty() {
            self.remove(key)
        } else {
            self.put(key, &encode(&waiting)?, 0, true)
        }
    }

    pub(super) fn remember_revision_outcome(
        &mut self,
        location: Location,
        event: Id,
        outcome: Outcome,
    ) -> Result<()> {
        if !matches!(outcome, Outcome::Waiting | Outcome::Inapplicable) {
            return Ok(());
        }
        let terminal = unavailable_key(location, event)?;
        if self.get(terminal)?.is_some() {
            return Ok(());
        }
        let mut waiting = self.waiting_revisions(location)?;
        let old = waiting.len();
        let already = waiting.contains(&event);
        if outcome == Outcome::Waiting && already {
            return Ok(());
        }
        if outcome == Outcome::Waiting
            && old < wire::MAX_WAITING
            && self.waiting_total()? < wire::MAX_ACCOUNT_WAITING
        {
            waiting.push(event).map_err(|_| Error::Quota)?;
            return self.replace_waiting(location, old, waiting);
        }
        if already {
            waiting.retain(|candidate| *candidate != event);
            self.replace_waiting(location, old, waiting)?;
        }
        self.put(terminal, &[1], 0, true)?;
        let total = self
            .unavailable_total(location)?
            .checked_add(1)
            .ok_or(Error::Quota)?;
        self.put(unavailable_total_key(location)?, &encode(&total)?, 0, true)
    }

    fn resolve_waiting(&mut self, location: Location, event: Id) -> Result<()> {
        let mut waiting = self.waiting_revisions(location)?;
        let old = waiting.len();
        waiting.retain(|candidate| *candidate != event);
        self.replace_waiting(location, old, waiting)
    }

    pub(super) fn reconcile_group_revision_dependencies(
        &mut self,
        record: &groups::Record,
    ) -> Result<()> {
        let location = Location::Group(record.id());
        let mut remaining = 2;
        for id in self.waiting_revisions(location)?.into_vec() {
            if remaining == 0 {
                break;
            }
            let (_, row) = self
                .application_history(record.id(), id)?
                .ok_or(Error::Integrity("waiting revision source"))?;
            let reply_revision = matches!(row.event, groups::Application::ReplyRevision(_));
            let (groups::Application::Revision(signed) | groups::Application::ReplyRevision(signed)) = row.event else {
                return Err(Error::Integrity("waiting revision kind"));
            };
            let outcome =
                if signed.data.head != record.head || record.phase != groups::Phase::Active {
                    Outcome::Inapplicable
                } else {
                    match self.apply_group_revision_kind(record, &signed, id, false, reply_revision) {
                        Err(Error::Conflict) => Outcome::Inapplicable,
                        other => other?,
                    }
                };
            match outcome {
                Outcome::Waiting => continue,
                Outcome::Inapplicable => self.remember_revision_outcome(location, id, outcome)?,
                _ => self.resolve_waiting(location, id)?,
            }
            remaining -= 1;
        }
        Ok(())
    }

    pub(super) fn clear_archived_revision(&mut self, id: Id, event: Id) -> Result<()> {
        let location = Location::Group(id);
        self.resolve_waiting(location, event)?;
        let chain = chain_key(location, event)?;
        if self.get(chain)?.is_some() {
            self.remove(chain)?;
            self.projection_changed = true;
        }
        let terminal = unavailable_key(location, event)?;
        if self.get(terminal)?.is_some() {
            self.remove(terminal)?;
            let total = self
                .unavailable_total(location)?
                .checked_sub(1)
                .ok_or(Error::Integrity("revision terminal count"))?;
            let key = unavailable_total_key(location)?;
            if total == 0 {
                self.remove(key)?;
            } else {
                self.put(key, &encode(&total)?, 0, true)?;
            }
        }
        Ok(())
    }

    pub(super) fn clear_archived_revision_head(
        &mut self,
        id: Id,
        head: group::Head,
        terminal: bool,
    ) -> Result<()> {
        let tag = tag_key(id, head)?;
        if self.get(tag)?.is_some() {
            self.remove(tag)?;
        }
        let capability = capability_key(Location::Group(id), if terminal { [0; 32] } else { head.id })?;
        if self.get(capability)?.is_some() {
            self.remove(capability)?;
            self.projection_changed = true;
        }
        Ok(())
    }

    pub(super) fn revision_roster(
        &mut self,
        id: Id,
        head: group::Head,
    ) -> Result<Option<RosterTag>> {
        self.get(tag_key(id, head)?)?
            .as_deref()
            .map(decode)
            .transpose()
    }

    pub(super) fn keep_revision_roster(
        &mut self,
        id: Id,
        head: group::Head,
        tag: &RosterTag,
    ) -> Result<()> {
        let key = tag_key(id, head)?;
        if let Some(raw) = self.get(key)? {
            if decode::<RosterTag>(&raw)? != *tag {
                return Err(Error::Conflict);
            }
        } else {
            self.put(key, &encode(tag)?, 0, true)?;
        }
        Ok(())
    }

    pub(super) fn group_revision_tag(&mut self, record: &groups::Record) -> Result<RosterTag> {
        let semantic = if record.kind()? == kilogram_protocol::channels_v1::Kind::Channel {
            self.channel_state(record.id())?
                .ok_or(Error::Conflict)?
                .membership
        } else {
            record.head.id
        };
        RosterTag::from_roster(semantic, &record.roster)
    }

    fn resolve_revision_roster(
        &mut self,
        record: &groups::Record,
        head: group::Head,
    ) -> Result<Option<RosterTag>> {
        if let Some(tag) = self.revision_roster(record.id(), head)? {
            return Ok(Some(tag));
        }
        if record.head == head && record.phase == groups::Phase::Active {
            return self.group_revision_tag(record).map(Some);
        }
        if record.kind()? == kilogram_protocol::channels_v1::Kind::Group
            && let Some((parent, _, fingerprint)) = record
                .transitions
                .iter()
                .find(|(parent, next, _)| *parent == head || *next == head)
        {
            let transition = self.group_transition_exact(record.id(), *fingerprint)?;
            let roster = if *parent == head {
                &transition.data.previous_roster
            } else {
                &transition.data.roster
            };
            return RosterTag::from_roster(head.id, roster).map(Some);
        }
        Ok(None)
    }

    pub(super) fn apply_group_revision_kind(
        &mut self,
        record: &groups::Record,
        event: &group::Signed<wire::Event>,
        id: Id,
        local: bool,
        reply_revision: bool,
    ) -> Result<Outcome> {
        use kilogram_protocol::replies_v1;
        if !self.root.layout.supports_revisions() || reply_revision && !self.root.layout.replies() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let channel = record.kind()? == kilogram_protocol::channels_v1::Kind::Channel;
        let location = Location::Group(record.id());
        let revision = &event.data.revision;
        event.data.check(channel).map_err(|_| Error::Conflict)?;
        if reply_revision && matches!(&revision.operation, wire::Operation::Edit(text) if text.len() > replies_v1::MAX_TEXT) {
            return Err(Error::Conflict);
        }
        let wire::Author::Member(author) = revision.original.author else {
            return Err(Error::Conflict);
        };
        event
            .verify(
                author.peer.device,
                match (channel, reply_revision) {
                    (true, true) => replies_v1::CHANNEL_REVISION,
                    (false, true) => replies_v1::GROUP_REVISION,
                    (true, false) => wire::CHANNEL_EVENT,
                    (false, false) => wire::GROUP_EVENT,
                },
                group::MAX_APPLICATION,
            )
            .map_err(|_| Error::Conflict)?;
        let current = self
            .resolve_revision_roster(record, event.data.head)?
            .ok_or(Error::Conflict)?;
        if !current.members.contains(&author) || revision.audience != Some(current.audience) {
            return Err(Error::Conflict);
        }
        if channel
            && (self
                .get(skipped_key(record.id(), revision.original.event)?)?
                .is_some()
                || self
                    .get(skipped_key(record.id(), revision.predecessor)?)?
                    .is_some())
        {
            return if local {
                Err(Error::Conflict)
            } else {
                Ok(Outcome::Inapplicable)
            };
        }
        let original_head = match revision.original.scope {
            wire::Scope::Group { head, .. } | wire::Scope::Channel { head, .. } => head,
            wire::Scope::Direct { .. } => return Err(Error::Conflict),
        };
        let Some((_, original)) = self.application_history(record.id(), revision.original.event)?
        else {
            return if local {
                Err(Error::Conflict)
            } else if original_head.epoch < record.head.epoch {
                Ok(Outcome::Inapplicable)
            } else {
                Ok(Outcome::Waiting)
            };
        };
        if original.waiting {
            return if local {
                Err(Error::Conflict)
            } else {
                Ok(Outcome::Waiting)
            };
        }
        if original.event.text().is_none()
            || matches!(original.event, groups::Application::Reply(_)) != reply_revision
        {
            return Err(Error::Conflict);
        }
        let original = original.event.header();
        let expected = if channel {
            wire::Scope::Channel {
                id: record.id(),
                head: original.head,
            }
        } else {
            wire::Scope::Group {
                id: record.id(),
                head: original.head,
            }
        };
        if expected != revision.original.scope
            || original.member != author.member
            || original.author != author.peer.device
        {
            return Err(Error::Conflict);
        }
        let Some(base) = self.resolve_revision_roster(record, original.head)? else {
            return if local {
                Err(Error::Conflict)
            } else {
                Ok(Outcome::Inapplicable)
            };
        };
        if !base.members.contains(&author) || revision.original.audience != Some(base.audience) {
            return Err(Error::Conflict);
        }
        self.keep_revision_roster(record.id(), original.head, &base)?;
        self.apply_revision_version(location, id, revision, Some(base), Some(current), local)
    }

    pub(super) fn apply_revision_version(
        &mut self,
        location: Location,
        event: Id,
        revision: &wire::Revision,
        original_audience: Option<RosterTag>,
        audience: Option<RosterTag>,
        local: bool,
    ) -> Result<Outcome> {
        let key = chain_key(location, revision.original.event)?;
        let previous = self.revision_chain(location, revision.original.event)?;
        let mut chain = match &previous {
            Some(chain) => chain.clone(),
            None => Chain::new(revision.original, original_audience)?,
        };
        if local && !chain.may_extend(revision, audience.as_ref()) {
            return Err(Error::Conflict);
        }
        let outcome = chain.accept(event, revision, audience)?;
        if matches!(outcome, Outcome::Applied | Outcome::Conflict)
            && previous.as_ref() != Some(&chain)
        {
            self.put(key, &encode(&chain)?, 0, true)?;
            self.projection_changed = true;
        }
        Ok(outcome)
    }

    pub(super) fn check_direct_revision(
        &mut self,
        c: u8,
        spec: &RuntimeContextSpec,
        head: &RuntimeHead,
        revision: &wire::Revision,
        role: u8,
    ) -> Result<bool> {
        self.check_direct_revision_kind(c, spec, head, revision, role, false)
    }

    pub(super) fn check_direct_revision_kind(
        &mut self,
        c: u8,
        spec: &RuntimeContextSpec,
        head: &RuntimeHead,
        revision: &wire::Revision,
        role: u8,
        reply_revision: bool,
    ) -> Result<bool> {
        use kilogram_protocol::ordered_dialog_v2::ParsedCredentialBundle;
        use kilogram_protocol::replies_v1;
        revision.check().map_err(|_| Error::Conflict)?;
        let context = self.root.context_id(c)?;
        let dialog = head.dialog.ok_or(Error::Conflict)?;
        let epoch = head.epoch.ok_or(Error::Conflict)?;
        if revision.original.scope
            != (wire::Scope::Direct {
                context,
                dialog,
                epoch,
            })
        {
            return Err(Error::Conflict);
        }
        let cert = ParsedCredentialBundle::parse(
            spec.credentials
                .get(usize::from(role))
                .ok_or(Error::Conflict)?,
        )
        .and_then(|bundle| bundle.verify_root())
        .map_err(|_| Error::Conflict)?;
        let peer = group::Peer {
            account: *cert.certificate().account_id().as_bytes(),
            device: *cert.certificate().device_id().as_bytes(),
            certificate: cert.cert_ref(),
        };
        if revision.original.author != (wire::Author::Direct { role, peer }) {
            return Err(Error::Conflict);
        }
        let (_, heads) = self.history_view(c)?;
        let Some((binding, _)) = self.history_projection(c, revision.original.event, &heads.view)? else {
            return Ok(false);
        };
        if (binding.kind == replies_v1::DIRECT_KIND) != reply_revision
            || reply_revision && matches!(&revision.operation, wire::Operation::Edit(text) if text.len() > replies_v1::MAX_TEXT)
        {
            return Err(Error::Conflict);
        }
        if self.direct_revision_original(c, revision.original.event)? != Some(revision.original) {
            return Err(Error::Conflict);
        }
        Ok(true)
    }

    pub(super) fn direct_revision_original(&mut self, c: u8, event: Id) -> Result<Option<wire::Original>> {
        use kilogram_protocol::ordered_dialog_v2::ParsedCredentialBundle;
        let (_, heads) = self.history_view(c)?;
        let Some((binding, HistoryBody::Text(_) | HistoryBody::Reply(_))) =
            self.history_projection(c, event, &heads.view)?
        else {
            return Ok(None);
        };
        if binding.format != 2 {
            return Ok(None);
        }
        let raw = self
            .get(Key::hash(c, Namespace::Event, event)?)?
            .ok_or(Error::Integrity("Missing revision origin source"))?;
        binding.verify_source(event, &raw)?;
        let original = history::protocol2::source::read_event2(&raw)?;
        let auth = self
            .get(Key::hash(c, Namespace::Auth, original.author)?)?
            .ok_or(Error::Integrity("Missing revision origin credential"))?;
        let cert = ParsedCredentialBundle::parse(&auth)
            .and_then(|bundle| bundle.verify_root())
            .map_err(|_| Error::Integrity("Revision origin credential"))?;
        if cert.reference() != original.author {
            return Err(Error::Integrity("Revision origin credential binding"));
        }
        let peer = group::Peer {
            account: *cert.certificate().account_id().as_bytes(),
            device: *cert.certificate().device_id().as_bytes(),
            certificate: cert.cert_ref(),
        };
        let scope = wire::Scope::Direct {
            context: original.scope.context,
            dialog: original.scope.dialog,
            epoch: original.scope.epoch,
        };
        Ok(Some(wire::Original {
            scope,
            event,
            author: wire::Author::Direct {
                role: binding.role,
                peer,
            },
            audience: None,
        }))
    }

    pub(super) fn reconcile_direct_revision_dependencies(
        &mut self,
        c: u8,
        spec: &RuntimeContextSpec,
        head: &RuntimeHead,
    ) -> Result<()> {
        let location = Location::Contact(c);
        let mut remaining = 2;
        for id in self.waiting_revisions(location)?.into_vec() {
            if remaining == 0 {
                break;
            }
            let (_, heads) = self.history_view(c)?;
            let Some((binding, HistoryBody::Revision(payload) | HistoryBody::ReplyRevision(payload))) =
                self.history_projection(c, id, &heads.view)?
            else {
                return Err(Error::Integrity("waiting direct revision source"));
            };
            let intent = payload.revision()?;
            let outcome = match self.check_direct_revision_kind(c, spec, head, &intent, binding.role,
                binding.kind == kilogram_protocol::replies_v1::DIRECT_REVISION_KIND) {
                Ok(true) => {
                    self.apply_revision_version(location, id, &intent, None, None, false)?
                }
                Ok(false) => continue,
                Err(Error::Conflict) => Outcome::Inapplicable,
                Err(error) => return Err(error),
            };
            match outcome {
                Outcome::Waiting => continue,
                Outcome::Inapplicable => self.remember_revision_outcome(location, id, outcome)?,
                _ => self.resolve_waiting(location, id)?,
            }
            remaining -= 1;
        }
        Ok(())
    }

    pub(super) fn reserve_direct_revision(
        &mut self,
        c: u8,
        revision: &wire::Revision,
    ) -> Result<()> {
        let location = Location::Contact(c);
        let current = self
            .revision_chain(location, revision.original.event)?
            .unwrap_or(Chain::new(revision.original, None)?);
        if !current.may_extend(revision, None) {
            return Err(Error::Conflict);
        }
        let key = indexed(
            location,
            b"vault/revisions/reservation",
            revision.original.event,
        )?;
        if self.get(key)?.is_some() {
            return Err(Error::Conflict);
        }
        self.put(key, &revision.request, 0, true)
    }

    pub(super) fn release_direct_revision(
        &mut self,
        c: u8,
        revision: &wire::Revision,
    ) -> Result<()> {
        let key = indexed(
            Location::Contact(c),
            b"vault/revisions/reservation",
            revision.original.event,
        )?;
        if self.get(key)?.as_deref() != Some(&revision.request) {
            return Err(Error::Conflict);
        }
        self.remove(key)
    }

    pub(super) fn terminal_revision(
        &mut self,
        c: u8,
        request: [u8; 16],
    ) -> Result<Option<HistoryRevision>> {
        self.get(terminal_key(c, request)?)?
            .map(HistoryRevision::from_bytes)
            .transpose()
    }

    pub(super) fn retire_direct_revision(
        &mut self,
        c: u8,
        head: &RuntimeHead,
        request: [u8; 16],
        sequence: u64,
    ) -> Result<()> {
        if self.terminal_revision(c, request)?.is_some() {
            return Ok(());
        }
        let Some((receipt, HistoryBody::Revision(payload) | HistoryBody::ReplyRevision(payload))) = self.runtime_request(c, request)?
        else {
            return Err(Error::Conflict);
        };
        if receipt.event.is_some() || receipt.queue_sequence != sequence {
            return Err(Error::Conflict);
        }
        let revision = payload.revision()?;
        let scope = Location::Contact(c);
        let chain = self
            .revision_chain(scope, revision.original.event)?
            .unwrap_or(Chain::new(revision.original, None)?);
        let current = head
            .dialog
            .zip(head.epoch)
            .map(|(dialog, epoch)| wire::Scope::Direct {
                context: head.context,
                dialog,
                epoch,
            });
        if current == Some(revision.original.scope) && chain.may_extend(&revision, None) {
            return Err(Error::Conflict);
        }
        self.put(terminal_key(c, request)?, payload.as_bytes(), 0, true)?;
        self.release_direct_revision(c, &revision)?;
        self.remove(Key::ordinal(c, Namespace::Queue, sequence)?)
    }
}

fn terminal_key(c: u8, request: [u8; 16]) -> Result<Key> {
    let id = group::digest(b"revisions/terminal-request", &request);
    indexed(Location::Contact(c), b"vault/revisions/terminal", id)
}

#[cfg(test)]
mod verification {
    use super::*;

    #[test]
    fn message_revisions_persistent_waiting_budget_counts_and_releases_across_scopes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let config = Config::default();
        let owner = ExpectedOwner { account: [21; 32], claim: [22; 32] };
        let mut repository = RuntimeRepository::create_account(
            StateDirectoryLock::acquire(dir.path())?,
            AccountCreationClaim { account: owner.account, claim: owner.claim,
                signing_secret: Zeroizing::new([23; 32]), encryption_secret: Zeroizing::new([24; 32]) },
            RuntimeEnrollment { device: [25; 32], certificate: vec![26; 32],
                authority: vec![27; 32], authority_revision: 1 }, config,
        )?;
        let layout = repository.attachment_layout()?;
        repository.account_commit(layout.generation, [30; 32], AccountOperation::InitializeAttachments(AttachmentUpgrade {
            source_generation: layout.generation, source_digest: layout.digest, token: [30; 32],
        }), &mut || Ok(()))?;
        for (marker, layout, operation) in [
            (31, RuntimeRepository::groups_layout as fn(&RuntimeRepository) -> Result<groups::Layout>, AccountOperation::InitializeGroups as fn(groups::GroupsUpgrade) -> AccountOperation),
            (32, RuntimeRepository::group_files_layout, AccountOperation::InitializeGroupFiles),
            (33, RuntimeRepository::channels_layout, AccountOperation::InitializeChannels),
            (34, RuntimeRepository::revisions_layout, AccountOperation::InitializeRevisions),
        ] {
            let layout = layout(&repository)?;
            let token = [marker; 32];
            repository.account_commit(layout.generation, token, operation(groups::GroupsUpgrade {
                source_generation: layout.generation, source_digest: layout.digest, token,
            }), &mut || Ok(()))?;
        }
        let sources = [Location::Contact(0), Location::Contact(1), Location::Group([40; 32]), Location::Group([41; 32])];
        let remaining = Location::Group([42; 32]);
        let mut outcomes = Vec::new();
        for (index, location) in sources.into_iter().enumerate() {
            for entry in 1..=wire::MAX_WAITING {
                outcomes.push((location, [index as u8 * 16 + entry as u8; 32], Outcome::Waiting));
            }
            if index == 0 {
                outcomes.push((sources[0], [100; 32], Outcome::Waiting));
            }
        }
        outcomes.push((remaining, [101; 32], Outcome::Waiting));
        waiting_commit(&mut repository, 1, outcomes, &mut || Ok(()))?;
        repository.read_groups(|work| {
            assert_eq!(work.waiting_total()?, wire::MAX_ACCOUNT_WAITING);
            for location in sources { assert_eq!(work.waiting_revisions(location)?.len(), wire::MAX_WAITING); }
            assert_eq!(work.unavailable_total(sources[0])?, 1);
            assert_eq!(work.unavailable_total(remaining)?, 1);
            assert!(work.waiting_revisions(remaining)?.is_empty());
            Ok(())
        })?;
        let generation = repository.generation();
        let advance = vec![
            (sources[0], [1; 32], Outcome::Inapplicable),
            (remaining, [101; 32], Outcome::Waiting),
            (remaining, [102; 32], Outcome::Waiting),
        ];
        assert!(matches!(waiting_commit(&mut repository, 2, advance.clone(), &mut || Err(Error::PolicyRejected("fixture post-plan refusal"))),
            Err(Error::PolicyRejected("fixture post-plan refusal"))));
        assert_eq!(repository.generation(), generation);
        drop(repository);
        let mut repository = RuntimeRepository::open(StateDirectoryLock::acquire(dir.path())?, owner, config)?;
        assert_eq!(repository.generation(), generation);
        repository.read_groups(|work| {
            assert_eq!(work.waiting_total()?, wire::MAX_ACCOUNT_WAITING);
            assert_eq!(work.waiting_revisions(sources[0])?.len(), wire::MAX_WAITING);
            assert!(work.waiting_revisions(remaining)?.is_empty());
            Ok(())
        })?;
        waiting_commit(&mut repository, 2, advance, &mut || Ok(()))?;
        repository.read_groups(|work| {
            assert_eq!(work.waiting_total()?, wire::MAX_ACCOUNT_WAITING);
            assert_eq!(work.waiting_revisions(sources[0])?.len(), wire::MAX_WAITING - 1);
            assert_eq!(&work.waiting_revisions(remaining)?[..], &[[102; 32]]);
            assert_eq!(work.unavailable_total(remaining)?, 1);
            assert_eq!(work.unavailable_total(sources[0])?, 2);
            Ok(())
        })?;
        let predecessor = repository.scoped_identity_layout()?;
        let token = [35; 32];
        let scoped = groups::GroupsUpgrade {
            source_generation: predecessor.generation,
            source_digest: predecessor.digest,
            token,
        };
        assert!(matches!(repository.account_commit(
            predecessor.generation, token, AccountOperation::InitializeScopedIdentity(scoped.clone()),
            &mut || Err(Error::PolicyRejected("fixture before scoped migration commit")),
        ), Err(Error::PolicyRejected("fixture before scoped migration commit"))));
        assert!(repository.scoped_identity_layout()?.upgrade.is_none());
        repository.account_commit(
            predecessor.generation, token, AccountOperation::InitializeScopedIdentity(scoped.clone()),
            &mut || Ok(()),
        )?;
        drop(repository);
        let mut repository = RuntimeRepository::open(StateDirectoryLock::acquire(dir.path())?, owner, config)?;
        assert_eq!(repository.scoped_identity_layout()?.upgrade, Some(scoped.clone()));
        assert!(repository.account_commit(
            predecessor.generation, token, AccountOperation::InitializeScopedIdentity(scoped),
            &mut || Ok(()),
        )?.duplicate);
        repository.read_groups(|work| {
            assert_eq!(work.waiting_total()?, wire::MAX_ACCOUNT_WAITING);
            assert_eq!(&work.waiting_revisions(remaining)?[..], &[[102; 32]]);
            Ok(())
        })?;
        println!("MESSAGE_REVISIONS_WAITING scope=8 account=32 direct_and_mls_keys=true gated_abort_reopen=true released_slot_admits_new_event=true terminal_event_never_readmitted=true");
        Ok(())
    }

    fn waiting_commit(repository: &mut RuntimeRepository, marker: u8,
        transitions: Vec<(Location, Id, Outcome)>, gate: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        let id = [marker; 32];
        repository.store.commit_with_gate(repository.generation(), id, id,
            CommitInput::RevisionWaitingFixture(transitions), 8192, Some(gate))?;
        Ok(())
    }

    #[test]
    fn message_revisions_version_and_conflict_metadata_have_exact_bounds() -> Result<()> {
        let original = wire::Original { scope: wire::Scope::Direct {
            context: [1; 32], dialog: [2; 32], epoch: [3; 32],
        }, event: [4; 32], author: wire::Author::Direct { role: 0, peer: group::Peer {
            account: [5; 32], device: [6; 32], certificate: [7; 32],
        } }, audience: None };
        let mut chain = Chain::new(original, None)?;
        for version in 1..=wire::MAX_EDITS {
            let revision = wire::Revision { original, predecessor: chain.current(), version,
                request: [version; 16], edit_stamp: [version; 32], audience: None,
                operation: wire::Operation::Edit(format!("Version {version}")) };
            assert_eq!(chain.accept([version + 32; 32], &revision, None)?, Outcome::Applied);
        }
        let predecessor = chain.current();
        let mut terminal = wire::Revision { original, predecessor, version: wire::MAX_EDITS + 1,
            request: [24; 16], edit_stamp: [24; 32], audience: None, operation: wire::Operation::Edit("Over the edit bound".into()) };
        assert!(!chain.may_extend(&terminal, None));
        terminal.operation = wire::Operation::Retract;
        assert_eq!(chain.accept([70; 32], &terminal, None)?, Outcome::Applied);
        for event in [72, 71, 73] {
            terminal.request = [event; 16];
            assert_eq!(chain.accept([event; 32], &terminal, None)?, Outcome::Conflict);
        }
        assert_eq!(chain.current(), predecessor);
        assert_eq!(chain.tip().map(|node| node.version), Some(wire::MAX_EDITS));
        assert_eq!(chain.conflict.map(|fork| fork.evidence), Some([[70; 32], [71; 32]]));
        let entries = chain.history().collect::<Vec<_>>();
        assert_eq!(entries.len(), usize::from(wire::MAX_EDITS) + 2);
        assert_eq!(entries.iter().filter(|row| row.disposition == HistoryDisposition::ConflictEvidence).count(), 2);
        assert_eq!(decode::<Chain>(&encode(&chain)?)?, chain);
        Ok(())
    }
}
