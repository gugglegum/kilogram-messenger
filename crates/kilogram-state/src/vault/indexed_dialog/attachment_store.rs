//! Ciphertext IO against paths derived from a retained account profile and a
//! locally assigned object ID. Only the repository can publish a verified copy.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Cursor, Read, Seek, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

use kilogram_protocol::attachments_v1::{
    BlobBinding, BlobDescriptor, BlobManifest, BlobScope, CHUNK_SIZE, ChunkCommitment,
    FileMetadata, MAX_MANIFEST, SEALED_OVERHEAD,
};
use thiserror::Error;
use zeroize::Zeroizing;

use super::{Id, open, seal};
use crate::local_save::{LocalSaveError, SaveDestination, destination_parent, save_local_file, save_recorded_local_file};

#[derive(Debug, Error)]
pub enum AttachmentIoError {
    #[error("Attachment I/O: {0}")]
    Io(#[from] io::Error),
    #[error("Attachment part write failed: {write}; cleanup also failed: {cleanup}")]
    PartCleanup {
        #[source]
        write: io::Error,
        cleanup: io::Error,
    },
    #[error(transparent)]
    Metadata(#[from] kilogram_protocol::attachments_v1::Error),
    #[error(transparent)]
    Cipher(#[from] super::Error),
    #[error(transparent)]
    Save(#[from] LocalSaveError),
    #[error("Attachment was cancelled")]
    Cancelled,
    #[error("Attachment length or digest mismatch")]
    ContentMismatch,
    #[error("Attachment source changed while it was being read")]
    SourceChanged,
    #[error("Invalid attachment storage object")]
    InvalidObject,
}
type Result<T> = std::result::Result<T, AttachmentIoError>;

pub struct ImportSource {
    file: File,
    metadata: FileMetadata,
    modified: SystemTime,
}

impl ImportSource {
    pub fn open(path: &Path) -> Result<Self> {
        destination_parent(path)?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(AttachmentIoError::InvalidObject)?;
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            options.share_mode(FILE_SHARE_READ);
        }
        let file = options.open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(AttachmentIoError::InvalidObject);
        }
        Ok(Self {
            file,
            metadata: FileMetadata::new(name.to_owned(), meta.len())?,
            modified: meta.modified()?,
        })
    }

    pub fn metadata(&self) -> &FileMetadata {
        &self.metadata
    }
}

pub struct AttachmentStore {
    root: PathBuf,
}

impl AttachmentStore {
    pub fn under_profile(profile: &Path) -> Result<Self> {
        let root = profile.join("attachments-v1");
        if !profile.is_absolute() {
            return Err(AttachmentIoError::InvalidObject);
        }
        match fs::create_dir(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        ensure_directory(&root)?;
        Ok(Self { root })
    }

    fn object(&self, id: Id) -> PathBuf {
        self.root
            .join(blake3::Hash::from_bytes(id).to_hex().as_str())
    }

    pub fn reserve_object(&self, id: Id) -> Result<()> {
        fs::create_dir(self.object(id))?;
        Ok(())
    }

    /// Only call this for a download object already reserved in the account DB.
    pub fn reopen_download(&self, id: Id) -> Result<()> {
        match self.reserve_object(id) {
            Err(AttachmentIoError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => {
                ensure_directory(&self.object(id))
            }
            result => result,
        }
    }

    /// Delete only the entries belonging to an already retired reservation.
    /// An unexpected entry prevents directory removal and retains the charge.
    pub fn remove_owned(&self, id: Id, size: u64) -> Result<()> {
        if size > kilogram_protocol::attachments_v1::MAX_SIZE {
            return Err(AttachmentIoError::InvalidObject);
        }
        let object = self.object(id);
        match ensure_directory(&object) {
            Err(AttachmentIoError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(());
            }
            result => result?,
        }
        for index in 0..size.div_ceil(CHUNK_SIZE as u64) as usize {
            remove_owned_file(&chunk_path(&object, index))?;
        }
        remove_owned_file(&object.join("manifest"))?;
        fs::remove_dir(object)?;
        Ok(())
    }

    /// The caller reserves quota and the object before giving the IO worker
    /// this source. An error leaves a known reservation for explicit cleanup.
    pub fn import<S: BlobScope>(
        &self,
        object_id: Id,
        binding: BlobBinding<S>,
        mut source: ImportSource,
        cancelled: impl Fn() -> bool,
    ) -> Result<BlobDescriptor<S>> {
        if binding.size() != source.metadata.size() {
            return Err(AttachmentIoError::SourceChanged);
        }
        let object = self.object(object_id);
        ensure_directory(&object)?;
        let prepared = write_parts(&object, binding, &mut source.file, &cancelled)?;
        source.file.rewind()?;
        let mut buffer = Zeroizing::new(vec![0; CHUNK_SIZE]);
        let mut check = blake3::Hasher::new();
        for index in 0..binding.chunk_count() {
            check_cancelled(&cancelled)?;
            let len = binding.chunk_len(index)?;
            source.file.read_exact(&mut buffer[..len])?;
            check.update(&buffer[..len]);
        }
        require_eof(&mut source.file)?;
        let metadata = source.file.metadata()?;
        if metadata.len() != source.metadata.size()
            || metadata.modified()? != source.modified
            || check.finalize().as_bytes() != &prepared.digest
        {
            return Err(AttachmentIoError::SourceChanged);
        }
        check_cancelled(&cancelled)?;
        prepared.finish(&object, binding, source.metadata)
    }

    pub fn reimport<A: BlobScope, B: BlobScope>(
        &self, source: Id, descriptor: &BlobDescriptor<A>, object: Id, binding: BlobBinding<B>,
        cancelled: impl Fn() -> bool,
    ) -> Result<BlobDescriptor<B>> {
        if source == object || binding.size() != descriptor.metadata.size() {
            return Err(AttachmentIoError::InvalidObject);
        }
        let destination = self.object(object);
        ensure_directory(&destination)?;
        let mut source = self.reader(source, descriptor)?;
        let prepared = write_parts(&destination, binding, &mut source, &cancelled)?;
        if prepared.digest != descriptor.plaintext_digest {
            return Err(AttachmentIoError::ContentMismatch);
        }
        check_cancelled(&cancelled)?;
        prepared.finish(&destination, binding, descriptor.metadata.clone())
    }

    pub fn read_manifest<S: BlobScope>(&self, object_id: Id, descriptor: &BlobDescriptor<S>) -> Result<Vec<u8>> {
        self.read_verified_manifest(object_id, descriptor)
            .map(|(ciphertext, _)| ciphertext)
    }

    fn read_verified_manifest<S: BlobScope>(
        &self,
        object_id: Id,
        descriptor: &BlobDescriptor<S>,
    ) -> Result<(Vec<u8>, BlobManifest<S>)> {
        let object = self.object(object_id);
        ensure_directory(&object)?;
        let ciphertext = read_bounded(&object.join("manifest"), MAX_MANIFEST)?;
        let manifest = open_manifest(descriptor, &ciphertext)?;
        Ok((ciphertext, manifest))
    }

    pub fn read_open_manifest<S: BlobScope>(
        &self,
        object_id: Id,
        descriptor: &BlobDescriptor<S>,
    ) -> Result<BlobManifest<S>> {
        self.read_verified_manifest(object_id, descriptor)
            .map(|(_, manifest)| manifest)
    }

    /// Only write the manifest while its database bit is unset.
    pub fn store_uncommitted_manifest<S: BlobScope>(
        &self,
        object_id: Id,
        descriptor: &BlobDescriptor<S>,
        ciphertext: &[u8],
    ) -> Result<()> {
        open_manifest(descriptor, ciphertext)?;
        let object = self.object(object_id);
        ensure_directory(&object)?;
        write_uncommitted(&object.join("manifest"), ciphertext)
    }

    pub fn read_chunk<S: BlobScope>(&self, object_id: Id, manifest: &BlobManifest<S>, index: usize) -> Result<Vec<u8>> {
        let entry = manifest
            .chunks()
            .get(index)
            .ok_or(AttachmentIoError::InvalidObject)?;
        let object = self.object(object_id);
        ensure_directory(&object)?;
        let ciphertext = read_bounded(
            &chunk_path(&object, index),
            entry.plaintext_len + SEALED_OVERHEAD,
        )?;
        check_commitment(entry, &ciphertext)?;
        Ok(ciphertext)
    }

    /// Only write a chunk whose database bit is unset.
    pub fn store_uncommitted_chunk<S: BlobScope>(
        &self,
        object_id: Id,
        descriptor: &BlobDescriptor<S>,
        manifest: &BlobManifest<S>,
        index: usize,
        ciphertext: &[u8],
    ) -> Result<()> {
        open_chunk(descriptor, manifest, index, ciphertext)?;
        let object = self.object(object_id);
        ensure_directory(&object)?;
        write_uncommitted(&chunk_path(&object, index), ciphertext)
    }

    pub fn verify<S: BlobScope>(
        &self,
        object_id: Id,
        descriptor: &BlobDescriptor<S>,
        cancelled: impl Fn() -> bool,
    ) -> Result<()> {
        let manifest = self.read_open_manifest(object_id, descriptor)?;
        let mut digest = blake3::Hasher::new();
        for index in 0..manifest.chunks().len() {
            check_cancelled(&cancelled)?;
            let ciphertext = self.read_chunk(object_id, &manifest, index)?;
            digest.update(&open_chunk(descriptor, &manifest, index, &ciphertext)?);
        }
        if digest.finalize().as_bytes() != &descriptor.plaintext_digest {
            return Err(AttachmentIoError::ContentMismatch);
        }
        Ok(())
    }

    /// Read one small verified copy without an export or a plaintext path.
    pub fn read_verified_bounded<S: BlobScope>(
        &self,
        object: Id,
        descriptor: &BlobDescriptor<S>,
        limit: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let size = usize::try_from(descriptor.metadata.size())
            .ok().filter(|size| (1..=limit).contains(size))
            .ok_or(AttachmentIoError::ContentMismatch)?;
        check_cancelled(&cancelled)?;
        let mut reader = self.reader(object, descriptor)?;
        let mut encoded = Zeroizing::new(Vec::new());
        encoded.try_reserve_exact(size).map_err(io::Error::other)?;
        encoded.resize(size, 0);
        let mut digest = blake3::Hasher::new();
        let mut offset = 0;
        while offset < size {
            check_cancelled(&cancelled)?;
            let count = reader.read(&mut encoded[offset..])?;
            if count == 0 {
                return Err(AttachmentIoError::ContentMismatch);
            }
            digest.update(&encoded[offset..offset + count]);
            offset += count;
        }
        check_cancelled(&cancelled)?;
        if reader.read(&mut [0])? != 0 || digest.finalize().as_bytes() != &descriptor.plaintext_digest {
            return Err(AttachmentIoError::ContentMismatch);
        }
        Ok(encoded)
    }

    pub fn export<S: BlobScope>(
        &self,
        object_id: Id,
        descriptor: &BlobDescriptor<S>,
        destination: SaveDestination,
        cancelled: impl Fn() -> bool,
    ) -> Result<()> {
        save_local_file(
            self.reader(object_id, descriptor)?,
            descriptor.metadata.size(),
            blake3::Hash::from_bytes(descriptor.plaintext_digest),
            destination,
            cancelled,
        )?;
        Ok(())
    }

    pub fn export_recorded<S: BlobScope>(
        &self,
        object_id: Id,
        descriptor: &BlobDescriptor<S>,
        destination: SaveDestination,
        id: Id,
        record_creation: impl FnOnce() -> io::Result<()>,
        before_publication: impl FnOnce() -> io::Result<bool>,
        cancelled: impl Fn() -> bool,
    ) -> Result<()> {
        save_recorded_local_file(
            self.reader(object_id, descriptor)?,
            descriptor.metadata.size(),
            blake3::Hash::from_bytes(descriptor.plaintext_digest),
            destination,
            id,
            record_creation,
            before_publication,
            cancelled,
        )?;
        Ok(())
    }

    fn reader<'a, S: BlobScope>(&'a self, object_id: Id, descriptor: &'a BlobDescriptor<S>) -> Result<AttachmentReader<'a, S>> {
        Ok(AttachmentReader {
            store: self,
            object_id,
            descriptor,
            manifest: self.read_open_manifest(object_id, descriptor)?,
            next: 0,
            chunk: Cursor::new(Zeroizing::new(Vec::new())),
        })
    }
}

struct Prepared {
    key: Zeroizing<Id>,
    digest: Id,
    chunks: Vec<ChunkCommitment>,
}

impl Prepared {
    fn finish<S: BlobScope>(
        self, object: &Path, binding: BlobBinding<S>, metadata: FileMetadata,
    ) -> Result<BlobDescriptor<S>> {
        let manifest = BlobManifest::new(binding, self.chunks)?;
        let ciphertext = seal(&self.key, &binding.manifest_aad()?, &manifest.encode()?)?;
        write_new(&object.join("manifest"), &ciphertext)?;
        Ok(BlobDescriptor::new(binding.attachment_id, binding.scope, metadata, self.digest, digest_of(&ciphertext), self.key))
    }
}

fn write_parts<S: BlobScope>(
    object: &Path, binding: BlobBinding<S>, source: &mut impl Read, cancelled: &impl Fn() -> bool,
) -> Result<Prepared> {
    let mut key = Zeroizing::new([0; 32]);
    getrandom::fill(key.as_mut()).map_err(|_| super::Error::Bound("secure random"))?;
    let mut buffer = Zeroizing::new(vec![0; CHUNK_SIZE]);
    let mut digest = blake3::Hasher::new();
    let mut chunks = Vec::with_capacity(binding.chunk_count());
    for index in 0..binding.chunk_count() {
        check_cancelled(cancelled)?;
        let len = binding.chunk_len(index)?;
        source.read_exact(&mut buffer[..len])?;
        digest.update(&buffer[..len]);
        let ciphertext = seal(&key, &binding.chunk_aad(index)?, &buffer[..len])?;
        write_new(&chunk_path(object, index), &ciphertext)?;
        chunks.push(ChunkCommitment {
            ciphertext_digest: digest_of(&ciphertext),
            plaintext_len: len,
        });
    }
    require_eof(source)?;
    Ok(Prepared { key, digest: *digest.finalize().as_bytes(), chunks })
}

pub fn open_manifest<S: BlobScope>(descriptor: &BlobDescriptor<S>, ciphertext: &[u8]) -> Result<BlobManifest<S>> {
    if ciphertext.len() > MAX_MANIFEST || digest_of(ciphertext) != descriptor.manifest_digest {
        return Err(AttachmentIoError::ContentMismatch);
    }
    let binding = descriptor.binding();
    let plaintext = open(
        descriptor.key(),
        &binding.manifest_aad()?,
        ciphertext,
        MAX_MANIFEST,
    )?;
    Ok(BlobManifest::decode(&plaintext, binding)?)
}

fn open_chunk<S: BlobScope>(
    descriptor: &BlobDescriptor<S>,
    manifest: &BlobManifest<S>,
    index: usize,
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    let entry = manifest
        .chunks()
        .get(index)
        .ok_or(AttachmentIoError::InvalidObject)?;
    check_commitment(entry, ciphertext)?;
    let binding = descriptor.binding();
    if entry.plaintext_len != binding.chunk_len(index)? {
        return Err(AttachmentIoError::ContentMismatch);
    }
    Ok(open(
        descriptor.key(),
        &binding.chunk_aad(index)?,
        ciphertext,
        entry.plaintext_len + SEALED_OVERHEAD,
    )?)
}

fn check_commitment(entry: &ChunkCommitment, ciphertext: &[u8]) -> Result<()> {
    if ciphertext.len() != entry.plaintext_len + SEALED_OVERHEAD
        || digest_of(ciphertext) != entry.ciphertext_digest
    {
        return Err(AttachmentIoError::ContentMismatch);
    }
    Ok(())
}

fn check_cancelled(cancelled: &impl Fn() -> bool) -> Result<()> {
    if cancelled() {
        return Err(AttachmentIoError::Cancelled);
    }
    Ok(())
}

fn digest_of(bytes: &[u8]) -> Id {
    *blake3::hash(bytes).as_bytes()
}

fn ensure_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(AttachmentIoError::InvalidObject);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(AttachmentIoError::InvalidObject);
        }
    }
    Ok(())
}

fn chunk_path(object: &Path, index: usize) -> PathBuf {
    object.join(format!("{index:03x}"))
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    write_new_with(
        path,
        |file| file.write_all(bytes).and_then(|()| file.sync_all()),
        |path| fs::remove_file(path),
    )
}

fn write_new_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
    cleanup: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<()> {
    let mut file = File::create_new(path)?;
    let result = write(&mut file);
    drop(file);
    match result {
        Ok(()) => Ok(()),
        Err(write) => match cleanup(path) {
            Ok(()) => Err(write.into()),
            Err(cleanup) => Err(AttachmentIoError::PartCleanup { write, cleanup }),
        },
    }
}

fn remove_owned_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => fs::remove_file(path)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        _ => return Err(AttachmentIoError::InvalidObject),
    }
    Ok(())
}

fn write_uncommitted(path: &Path, bytes: &[u8]) -> Result<()> {
    match write_new(path, bytes) {
        Err(AttachmentIoError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => {
            let existing = read_bounded(path, bytes.len())?;
            if existing == bytes {
                OpenOptions::new().write(true).open(path)?.sync_all()?;
                return Ok(());
            }
            if bytes.starts_with(&existing) {
                // A failed write from an earlier version (or interruption) can
                // leave this exact prefix at a reserved, uncommitted part name.
                remove_owned_file(path)?;
                return write_new(path, bytes);
            }
            Err(AttachmentIoError::ContentMismatch)
        }
        result => result,
    }
}

fn read_bounded(path: &Path, cap: usize) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() > cap as u64 {
        return Err(AttachmentIoError::InvalidObject);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(AttachmentIoError::InvalidObject);
        }
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(path)?
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > cap {
        return Err(AttachmentIoError::ContentMismatch);
    }
    Ok(bytes)
}

fn require_eof(file: &mut impl Read) -> Result<()> {
    match file.read_exact(&mut [0]) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
        Ok(()) => Err(AttachmentIoError::SourceChanged),
        Err(error) => Err(error.into()),
    }
}

struct AttachmentReader<'a, S> {
    store: &'a AttachmentStore,
    object_id: Id,
    descriptor: &'a BlobDescriptor<S>,
    manifest: BlobManifest<S>,
    next: usize,
    chunk: Cursor<Zeroizing<Vec<u8>>>,
}

impl<S: BlobScope> Read for AttachmentReader<'_, S> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.chunk.position() == self.chunk.get_ref().len() as u64 {
            if self.next == self.manifest.chunks().len() {
                return Ok(0);
            }
            let ciphertext = self
                .store
                .read_chunk(self.object_id, &self.manifest, self.next)
                .map_err(io::Error::other)?;
            self.chunk = Cursor::new(
                open_chunk(self.descriptor, &self.manifest, self.next, &ciphertext)
                    .map_err(io::Error::other)?,
            );
            self.next += 1;
        }
        let buffer: &mut Cursor<Zeroizing<Vec<u8>>> = &mut self.chunk;
        let mut readable = &buffer.get_ref()[buffer.position() as usize..];
        let count = readable.read(output)?;
        buffer.set_position(buffer.position() + count as u64);
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kilogram_protocol::attachments_v1::{FileBinding, FileScope};

    fn leave_partial(path: &Path, ciphertext: &[u8]) -> Result<()> {
        let prefix = &ciphertext[..ciphertext.len() / 2];
        let result = write_new_with(
            path,
            |file| {
                file.write_all(prefix)?;
                Err(io::Error::from(io::ErrorKind::WriteZero))
            },
            |_| Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        );
        assert!(
            matches!(result, Err(AttachmentIoError::PartCleanup { ref write, ref cleanup })
            if write.kind() == io::ErrorKind::WriteZero && cleanup.kind() == io::ErrorKind::PermissionDenied)
        );
        assert_eq!(fs::read(path)?, prefix);
        Ok(())
    }

    #[test]
    fn encrypted_copy_survives_source_change_and_exports_recipient_bytes() -> Result<()> {
        let sender_home = tempfile::tempdir()?;
        let receiver_home = tempfile::tempdir()?;
        let sender = AttachmentStore::under_profile(sender_home.path())?;
        let receiver = AttachmentStore::under_profile(receiver_home.path())?;
        let source = sender_home.path().join("документ.bin");
        let original: Vec<u8> = (0..=255).cycle().take(2 * CHUNK_SIZE + 9).collect();
        fs::write(&source, &original)?;
        let scope = FileScope {
            context: [1; 32],
            sender_account: [2; 32],
            sender_device: [3; 32],
            recipient_account: [4; 32],
            recipient_device: [5; 32],
        };
        let binding = FileBinding::new([6; 32], scope, original.len() as u64)?;
        let send_id = [7; 32];
        let receive_id = [8; 32];
        sender.reserve_object(send_id)?;
        receiver.reserve_object(receive_id)?;
        let descriptor = sender.import(send_id, binding, ImportSource::open(&source)?, || false)?;
        fs::write(source, b"this file changed after Ready")?;

        let sealed_manifest = sender.read_manifest(send_id, &descriptor)?;
        let manifest = open_manifest(&descriptor, &sealed_manifest)?;
        let object = receiver.object(receive_id);
        leave_partial(&object.join("manifest"), &sealed_manifest)?;
        receiver.store_uncommitted_manifest(receive_id, &descriptor, &sealed_manifest)?;
        assert_eq!(
            receiver.read_manifest(receive_id, &descriptor)?,
            sealed_manifest
        );
        let first = sender.read_chunk(send_id, &manifest, 0)?;
        let mut bad = first.clone();
        bad[15] ^= 1;
        assert!(matches!(
            receiver.store_uncommitted_chunk(receive_id, &descriptor, &manifest, 0, &bad),
            Err(AttachmentIoError::ContentMismatch)
        ));
        assert!(!chunk_path(&receiver.object(receive_id), 0).exists());
        let first_path = chunk_path(&object, 0);
        let partial_failure = write_new_with(
            &first_path,
            |file| {
                file.write_all(&first[..12])?;
                Err(io::Error::from(io::ErrorKind::WriteZero))
            },
            |path| fs::remove_file(path),
        );
        assert!(
            matches!(partial_failure, Err(AttachmentIoError::Io(error)) if error.kind() == io::ErrorKind::WriteZero)
        );
        assert!(!first_path.exists());
        leave_partial(&first_path, &first)?;
        for index in (0..binding.chunk_count()).rev() {
            let ciphertext = sender.read_chunk(send_id, &manifest, index)?;
            assert_ne!(
                ciphertext,
                original[index * CHUNK_SIZE..][..binding.chunk_len(index)?]
            );
            receiver.store_uncommitted_chunk(
                receive_id,
                &descriptor,
                &manifest,
                index,
                &ciphertext,
            )?;
        }
        receiver.verify(receive_id, &descriptor, || false)?;
        let output = receiver_home.path().join("сохранено.bin");
        receiver.export(
            receive_id,
            &descriptor,
            SaveDestination::CreateNew(output.clone()),
            || false,
        )?;
        assert_eq!(fs::read(output)?, original);
        // Verification of an existing completed part never invokes the recovery writer.
        fs::write(&first_path, &bad)?;
        assert!(matches!(
            receiver.verify(receive_id, &descriptor, || false),
            Err(AttachmentIoError::ContentMismatch)
        ));
        assert_eq!(fs::read(first_path)?, bad);
        Ok(())
    }
}
