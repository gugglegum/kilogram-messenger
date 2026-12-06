//! Protected group-file records that share the account writer and file budget.

use super::*;
use kilogram_protocol::{
    attachments_v1::CHUNK_SIZE,
    group_files_v1::{self as file, Audience, GroupFileDescriptor, GroupFileScope, LeafIdentity},
    groups_v1 as group,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

const COPY_LIMIT: usize = 64;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Download {
    pub event: Id,
    pub manifest: bool,
    pub chunks: [u64; 8],
    pub paused: bool,
    pub problem: Option<DownloadProblem>,
}

impl Download {
    pub fn has(&self, index: usize) -> bool {
        self.chunks
            .get(index / 64)
            .is_some_and(|bits| bits & (1 << (index % 64)) != 0)
    }

    pub fn next_chunk(&self, size: u64) -> Option<usize> {
        (0..size.div_ceil(CHUNK_SIZE as u64) as usize).find(|index| !self.has(*index))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum State {
    Importing,
    Ready,
    Sent(Id),
    Download(Download),
    Verified {
        event: Id,
        reported: Option<group::Head>,
        deadline: u64,
    },
    Retiring {
        event: Option<Id>,
        cleanup_failed: bool,
    },
}

impl State {
    pub fn event(&self) -> Option<Id> {
        match self {
            Self::Sent(id) => Some(*id),
            Self::Verified { event, .. } => Some(*event),
            Self::Download(download) => Some(download.event),
            Self::Retiring { event, .. } => *event,
            Self::Importing | Self::Ready => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Copy {
    pub object: Id,
    pub attachment: Id,
    pub scope: GroupFileScope,
    pub size: u64,
    pub revision: u64,
    pub state: State,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct FileRecord {
    pub audience: Audience,
    pub verified: group::Limited<LeafIdentity, { group::MEMBERS - 1 }>,
    descriptor: Vec<u8>,
}

impl Drop for FileRecord {
    fn drop(&mut self) {
        self.descriptor.zeroize();
    }
}

impl FileRecord {
    pub fn new(audience: Audience, descriptor: &GroupFileDescriptor) -> Result<Self> {
        Ok(Self {
            audience,
            verified: Default::default(),
            descriptor: descriptor
                .encode()
                .map_err(|_| Error::Bound("group descriptor"))?
                .to_vec(),
        })
    }

    pub fn descriptor(&self) -> Result<GroupFileDescriptor> {
        GroupFileDescriptor::decode(&self.descriptor)
            .map_err(|_| Error::Integrity("group descriptor"))
    }
}

#[derive(Clone, Serialize)]
pub enum Change {
    Reserve(Copy),
    Ready {
        object: Id,
        revision: u64,
        file: FileRecord,
    },
    Receive {
        event: Id,
        file: FileRecord,
    },
    Remember(Intent),
    CancelIntent(Intent),
    Publish {
        intent: Intent,
        event: Id,
    },
    Download {
        group: Id,
        event: Id,
        object: Id,
    },
    Pause {
        object: Id,
        revision: u64,
        paused: bool,
    },
    Part {
        object: Id,
        revision: u64,
        index: Option<u16>,
    },
    Verified {
        object: Id,
        revision: u64,
        deadline: u64,
    },
    Reported {
        object: Id,
        revision: u64,
        head: group::Head,
    },
    Block {
        object: Id,
        revision: u64,
        reason: DownloadProblem,
    },
    PeerVerified {
        group: Id,
        event: Id,
        leaf: LeafIdentity,
    },
    Retire {
        object: Id,
        revision: u64,
    },
    Removed {
        object: Id,
        revision: u64,
        cleanup_failed: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Intent {
    pub group: Id,
    pub head: group::Head,
    pub request: group::RequestId,
    pub object: Id,
    pub revision: u64,
}

impl Intent {
    pub fn digest(self) -> Result<Id> {
        Ok(group::digest(b"group-file-send-intent-v1", &encode(&self)?))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Catalogue(group::Limited<Copy, COPY_LIMIT>);

fn key(kind: &[u8], group: Id, id: Id) -> Result<Key> {
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::GroupCatalogue,
        group::digest(kind, &[group, id].concat()),
    )
}

fn catalogue_key() -> Result<Key> {
    key(b"group-file-copies-v1", [0; 32], [0; 32])
}

fn file_key(group: Id, event: Id) -> Result<Key> {
    key(b"group-file-descriptor-v1", group, event)
}

fn draft_key(object: Id) -> Result<Key> {
    key(b"group-file-draft-v1", [0; 32], object)
}

fn intent_key(object: Id) -> Result<Key> {
    key(b"group-file-intent-v1", [0; 32], object)
}

fn encode<T: Serialize>(value: &T) -> Result<Zeroizing<Vec<u8>>> {
    group::encode(value, MAX_VALUE)
        .map(Zeroizing::new)
        .map_err(|_| Error::Bound("group file record"))
}

fn decode<T: Serialize + for<'de> Deserialize<'de>>(bytes: Vec<u8>) -> Result<T> {
    group::decode(&Zeroizing::new(bytes), MAX_VALUE)
        .map_err(|_| Error::Integrity("group file record"))
}

impl RuntimeRepository {
    pub fn can_archive_group_files(&self, id: Id) -> Result<bool> {
        self.read_groups(|work| work.group_files_archivable(id, false))
    }

    pub fn group_file_copies(&self) -> Result<Vec<Copy>> {
        self.read_groups(|work| Ok(work.group_file_catalogue()?.0.into_vec()))
    }

    pub fn group_file(&self, group: Id, event: Id) -> Result<Option<FileRecord>> {
        self.read_groups(|work| work.get(file_key(group, event)?)?.map(decode).transpose())
    }

    pub fn group_file_draft(&self, object: Id) -> Result<Option<FileRecord>> {
        self.read_groups(|work| work.get(draft_key(object)?)?.map(decode).transpose())
    }

    pub fn group_file_intent(&self, object: Id) -> Result<Option<Intent>> {
        self.read_groups(|work| work.get(intent_key(object)?)?.map(decode).transpose())
    }

    pub fn group_has_file_epoch(&self, id: Id, head: group::Head) -> Result<bool> {
        self.read_groups(|work| {
            Ok(work
                .get(epoch_key(id)?)?
                .map(decode::<group::Head>)
                .transpose()?
                == Some(head))
        })
    }
}

fn epoch_key(id: Id) -> Result<Key> {
    key(b"group-file-epoch-v1", id, [0; 32])
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>>
    Work<'_, N, V>
{
    fn group_file_catalogue(&mut self) -> Result<Catalogue> {
        if !self.root.layout.supports_group_files() {
            return Ok(Catalogue::default());
        }
        self.get(catalogue_key()?)?
            .map(decode)
            .transpose()
            .map(Option::unwrap_or_default)
    }

    pub(super) fn group_file_quota(&mut self, catalogue: &attachments::Catalogue) -> Result<()> {
        catalogue.check_group_copies(&self.group_file_catalogue()?.0)
    }

    pub(super) fn prepare_group_export(&mut self, object: Id, revision: u64) -> Result<u64> {
        let mut catalogue = self.group_file_catalogue()?;
        let copy = exact(&mut catalogue, object, revision)?;
        if !matches!(copy.state, State::Sent(_) | State::Verified { .. }) {
            return Err(Error::Conflict);
        }
        let size = copy.size;
        self.put(catalogue_key()?, &encode(&catalogue)?, 0, true)?;
        Ok(size)
    }

    pub(super) fn group_export_owner(&mut self, object: Id) -> Result<Option<Id>> {
        Ok(self
            .group_file_catalogue()?
            .0
            .iter()
            .find(|copy| copy.object == object)
            .map(|copy| copy.scope.group))
    }

    pub(super) fn reaction_group_file(&mut self, id: Id, event: Id) -> Result<Option<FileRecord>> {
        self.get(file_key(id, event)?)?.map(decode).transpose()
    }

    pub(super) fn remove_group_file_history(&mut self, id: Id, event: Id) -> Result<()> {
        let destination = file_key(id, event)?;
        if self.get(destination)?.is_some() {
            self.remove(destination)?;
        }
        Ok(())
    }

    pub(super) fn group_files_archivable(&mut self, id: Id, reclaim: bool) -> Result<bool> {
        let direct = self.attachment_catalogue()?;
        for copy in self
            .group_file_catalogue()?
            .0
            .iter()
            .filter(|copy| copy.scope.group == id)
        {
            if reclaim
                || direct.has_exports(copy.object)
                || self.get(intent_key(copy.object)?)?.is_some()
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn remove_group_file_epoch(&mut self, id: Id) -> Result<()> {
        let destination = epoch_key(id)?;
        if self.get(destination)?.is_some() {
            self.remove(destination)?;
        }
        Ok(())
    }

    pub(super) fn apply_group_file(&mut self, change: Change) -> Result<()> {
        if !self.root.layout.supports_group_files() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        match change {
            Change::Receive { event, file } => {
                let descriptor = file.descriptor()?;
                return self.store_group_file(event, descriptor.scope, &file);
            }
            Change::PeerVerified { group, event, leaf } => {
                let destination = file_key(group, event)?;
                let mut file: FileRecord = decode(self.get(destination)?.ok_or(Error::Conflict)?)?;
                if !file.audience.contains(&leaf) {
                    return Err(Error::Conflict);
                }
                if !file.verified.contains(&leaf) {
                    file.verified.push(leaf).map_err(|_| Error::Quota)?;
                    self.put(destination, &encode(&file)?, 0, true)?;
                }
                return Ok(());
            }
            _ => {}
        }
        let direct = self.attachment_catalogue()?;
        let mut catalogue = self.group_file_catalogue()?;
        match change {
            Change::Reserve(copy) => {
                if copy.revision != 1 || copy.state != State::Importing {
                    return Err(Error::Conflict);
                }
                catalogue.0.push(copy).map_err(|_| Error::Quota)?;
            }
            Change::Ready {
                object,
                revision,
                file,
            } => {
                let copy = exact(&mut catalogue, object, revision)?;
                if copy.state != State::Importing {
                    return Err(Error::Conflict);
                }
                check_descriptor(copy, &file)?;
                copy.state = State::Ready;
                self.put(draft_key(object)?, &encode(&file)?, 0, true)?;
            }
            Change::Remember(intent) => {
                let copy = catalogue
                    .0
                    .iter()
                    .find(|copy| copy.object == intent.object)
                    .ok_or(Error::Conflict)?;
                if copy.revision != intent.revision
                    || copy.scope.group != intent.group
                    || copy.scope.origin != intent.head
                    || copy.state != State::Ready
                {
                    return Err(Error::Conflict);
                }
                let key = intent_key(intent.object)?;
                if let Some(raw) = self.get(key)? {
                    if decode::<Intent>(raw)? != intent {
                        return Err(Error::Conflict);
                    }
                } else {
                    self.put(key, &encode(&intent)?, 0, true)?;
                }
                return Ok(());
            }
            Change::CancelIntent(intent) => {
                let key = intent_key(intent.object)?;
                if self.get(key)?.map(decode::<Intent>).transpose()? != Some(intent) {
                    return Err(Error::Conflict);
                }
                return self.remove(key);
            }
            Change::Publish { intent, event } => {
                let pending = intent_key(intent.object)?;
                if self.get(pending)?.map(decode::<Intent>).transpose()? != Some(intent) {
                    return Err(Error::Conflict);
                }
                let copy = exact(&mut catalogue, intent.object, intent.revision)?;
                if copy.state != State::Ready {
                    return Err(Error::Conflict);
                }
                let draft = draft_key(intent.object)?;
                let file = decode(self.get(draft)?.ok_or(Error::Conflict)?)?;
                check_descriptor(copy, &file)?;
                self.store_group_file(event, copy.scope, &file)?;
                self.remove(draft)?;
                self.remove(pending)?;
                copy.state = State::Sent(event);
            }
            Change::Download {
                group,
                event,
                object,
            } => {
                let file: FileRecord =
                    decode(self.get(file_key(group, event)?)?.ok_or(Error::Conflict)?)?;
                let descriptor = file.descriptor()?;
                let (_, row) = self
                    .application_history(group, event)?
                    .ok_or(Error::Conflict)?;
                if row.waiting || !matches!(row.event, groups::Application::File(_)) {
                    return Err(Error::Conflict);
                }
                catalogue
                    .0
                    .push(Copy {
                        object,
                        attachment: descriptor.attachment_id,
                        scope: descriptor.scope,
                        size: descriptor.metadata.size(),
                        revision: 1,
                        state: State::Download(Download {
                            event,
                            manifest: false,
                            chunks: [0; 8],
                            paused: false,
                            problem: None,
                        }),
                    })
                    .map_err(|_| Error::Quota)?;
            }
            Change::Pause {
                object,
                revision,
                paused,
            } => {
                let download = download(exact(&mut catalogue, object, revision)?)?;
                download.paused = paused;
                if !paused {
                    download.problem = None;
                }
            }
            Change::Part {
                object,
                revision,
                index,
            } => {
                let copy = exact(&mut catalogue, object, revision)?;
                let size = copy.size;
                let download = download(copy)?;
                if download.paused || download.problem.is_some() {
                    return Err(Error::Conflict);
                }
                if let Some(index) = index {
                    let index = usize::from(index);
                    if !download.manifest || download.next_chunk(size) != Some(index) {
                        return Err(Error::Conflict);
                    }
                    download.chunks[index / 64] |= 1 << (index % 64);
                } else if std::mem::replace(&mut download.manifest, true) {
                    return Err(Error::Conflict);
                }
            }
            Change::Verified {
                object,
                revision,
                deadline,
            } => {
                let copy = exact(&mut catalogue, object, revision)?;
                let size = copy.size;
                let download = download(copy)?;
                if !download.manifest
                    || download.next_chunk(size).is_some()
                    || download.paused
                    || download.problem.is_some()
                {
                    return Err(Error::Conflict);
                }
                copy.state = State::Verified {
                    event: download.event,
                    reported: None,
                    deadline,
                };
            }
            Change::Reported {
                object,
                revision,
                head,
            } => {
                let copy = catalogue
                    .0
                    .iter_mut()
                    .find(|copy| copy.object == object)
                    .ok_or(Error::Conflict)?;
                if copy.revision != revision {
                    return Err(Error::StaleGeneration);
                }
                let State::Verified { reported, .. } = &mut copy.state else {
                    return Err(Error::Conflict);
                };
                // This receipt updates delivery metadata. The verified bytes
                // and the revision captured by an open Save As stay the same.
                *reported = Some(head);
            }
            Change::Block {
                object,
                revision,
                reason,
            } => {
                let download = download(exact(&mut catalogue, object, revision)?)?;
                download.problem = Some(reason);
            }
            Change::Retire { object, revision } => {
                if direct.has_exports(object) || self.get(intent_key(object)?)?.is_some() {
                    return Err(Error::Conflict);
                }
                let copy = exact(&mut catalogue, object, revision)?;
                copy.state = State::Retiring {
                    event: copy.state.event(),
                    cleanup_failed: false,
                };
            }
            Change::Removed {
                object,
                revision,
                cleanup_failed,
            } => {
                let copy = exact(&mut catalogue, object, revision)?;
                let State::Retiring {
                    cleanup_failed: previous,
                    ..
                } = &mut copy.state
                else {
                    return Err(Error::Conflict);
                };
                *previous = cleanup_failed;
                if !cleanup_failed {
                    if self.get(draft_key(object)?)?.is_some() {
                        self.remove(draft_key(object)?)?;
                    }
                    catalogue.0.retain(|copy| copy.object != object);
                }
            }
            Change::Receive { .. } | Change::PeerVerified { .. } => unreachable!(),
        }
        direct.check_group_copies(&catalogue.0)?;
        self.put(catalogue_key()?, &encode(&catalogue)?, 0, true)
    }

    fn store_group_file(
        &mut self,
        event: Id,
        scope: GroupFileScope,
        file: &FileRecord,
    ) -> Result<()> {
        let group = scope.group;
        let (_, row) = self
            .application_history(group, event)?
            .ok_or(Error::Conflict)?;
        let groups::Application::File(signed) = row.event else {
            return Err(Error::Conflict);
        };
        let descriptor = file.descriptor()?;
        let record = self.group_record(group)?.ok_or(Error::Conflict)?;
        match record.kind()? {
            kilogram_protocol::channels_v1::Kind::Group => {
                file::FileEvent::verify(&signed, scope, &descriptor).map_err(|_| Error::Conflict)?;
            }
            kilogram_protocol::channels_v1::Kind::Channel => {
                let publisher = record.roster.iter().find(|leaf| leaf.data.peer == record.genesis.data.creator)
                    .ok_or(Error::Conflict)?;
                let state = self.channel_state(group)?.ok_or(Error::Conflict)?;
                let (expected, audience) = GroupFileScope::from_channel(state.membership, publisher, &record.roster)
                    .map_err(|_| Error::Conflict)?;
                if expected != scope || audience != file.audience || record.head != signed.data.scope.origin {
                    return Err(Error::Conflict);
                }
                file::FileEvent::verify_channel(&signed, record.head, scope, &descriptor)
                    .map_err(|_| Error::Conflict)?;
            }
        }
        if file::audience_digest(&file.audience).ok() != Some(scope.audience) {
            return Err(Error::Conflict);
        }
        let destination = file_key(group, event)?;
        if self.get(destination)?.is_some() {
            return Err(Error::Conflict);
        }
        self.put(destination, &encode(file)?, 0, true)?;
        self.put(epoch_key(group)?, &encode(&signed.data.scope.origin)?, 0, true)?;
        Ok(())
    }
}

fn check_descriptor(copy: &Copy, file: &FileRecord) -> Result<()> {
    let descriptor = file.descriptor()?;
    if copy.scope != descriptor.scope
        || copy.attachment != descriptor.attachment_id
        || copy.size != descriptor.metadata.size()
        || file::audience_digest(&file.audience).ok() != Some(copy.scope.audience)
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn exact(catalogue: &mut Catalogue, object: Id, revision: u64) -> Result<&mut Copy> {
    let copy = catalogue
        .0
        .iter_mut()
        .find(|copy| copy.object == object)
        .ok_or(Error::Conflict)?;
    if copy.revision != revision {
        return Err(Error::StaleGeneration);
    }
    copy.revision = copy
        .revision
        .checked_add(1)
        .ok_or(Error::Bound("group file revision"))?;
    Ok(copy)
}

fn download(copy: &mut Copy) -> Result<&mut Download> {
    match &mut copy.state {
        State::Download(download) => Ok(download),
        _ => Err(Error::Conflict),
    }
}
