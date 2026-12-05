//! Save a verified byte stream to a user-selected file in a trusted local directory.

use std::{
    fs,
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;
use thiserror::Error;
use zeroize::Zeroizing;

const BUFFER_SIZE: usize = 16 * 1024;

/// A selection and the caller's consent to save to that exact path.
#[derive(Debug)]
pub enum SaveDestination {
    CreateNew(PathBuf),
    /// The caller obtained explicit confirmation for this file and path.
    ConfirmedReplace(PathBuf),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ExportObservation {
    Unchecked,
    Present,
    Missing,
    Different,
    TemporaryOnly,
    BothPaths,
    Unavailable,
}

pub fn export_temporary_name(id: [u8; 32]) -> String {
    format!(".kilogram-export-{}.tmp", blake3::Hash::from_bytes(id).to_hex())
}

#[derive(Debug, Error)]
pub enum LocalSaveError {
    #[error("Unsupported save destination {0:?}")]
    InvalidDestination(PathBuf),
    #[error("Save destination already exists: {0:?}")]
    DestinationExists(PathBuf),
    #[error("Save cancelled")]
    Cancelled,
    #[error("Publication stopped with a retained temporary file")]
    PublicationInterrupted,
    #[error("Failed to read the source: {0}")]
    SourceRead(#[source] io::Error),
    #[error("File contents differ from the expected size of {expected} bytes")]
    SizeMismatch { expected: u64 },
    #[error("Temporary file contents differ from the expected BLAKE3 digest")]
    DigestMismatch,
    #[error("Failed to {operation} at {path:?}: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{source}. Failed to remove temporary file {path:?}: {cleanup_error}")]
    Cleanup {
        #[source]
        source: Box<LocalSaveError>,
        path: PathBuf,
        cleanup_error: io::Error,
    },
}

/// Copies and verifies the source before publishing the file with `tempfile`.
///
/// The caller supplies an absolute path in a trusted, existing local directory.
/// Cancellation is cooperative between reads and at the final publish check.
/// A cancellation after that check cannot retract the published file.
pub fn save_local_file(
    source: impl Read,
    expected_size: u64,
    expected_digest: blake3::Hash,
    destination: SaveDestination,
    cancelled: impl Fn() -> bool,
) -> Result<(), LocalSaveError> {
    save(source, expected_size, expected_digest, destination, None, || Ok(()), || Ok(true), cancelled)
}

pub(crate) fn save_recorded_local_file(
    source: impl Read,
    expected_size: u64,
    expected_digest: blake3::Hash,
    destination: SaveDestination,
    id: [u8; 32],
    record_creation: impl FnOnce() -> io::Result<()>,
    before_publication: impl FnOnce() -> io::Result<bool>,
    cancelled: impl Fn() -> bool,
) -> Result<(), LocalSaveError> {
    let name = export_temporary_name(id);
    save(source, expected_size, expected_digest, destination, Some(&name), record_creation, before_publication, cancelled)
}

fn save(
    mut source: impl Read,
    expected_size: u64,
    expected_digest: blake3::Hash,
    destination: SaveDestination,
    name: Option<&str>,
    record_creation: impl FnOnce() -> io::Result<()>,
    before_publication: impl FnOnce() -> io::Result<bool>,
    cancelled: impl Fn() -> bool,
) -> Result<(), LocalSaveError> {
    let (path, replace) = match destination {
        SaveDestination::CreateNew(path) => (path, false),
        SaveDestination::ConfirmedReplace(path) => (path, true),
    };
    check_cancelled(&cancelled)?;
    let parent = destination_parent(&path)?;
    let mut temporary = match name {
        Some(name) => {
            if names_temporary(&path, name) {
                return Err(LocalSaveError::InvalidDestination(path));
            }
            tempfile::Builder::new().prefix(name).rand_bytes(0).tempfile_in(parent)
        }
        None => NamedTempFile::new_in(parent),
    }
    .map_err(io_at("create the temporary file", parent))?;
    if let Err(error) = record_creation() {
        let error = if cancelled() { LocalSaveError::Cancelled } else {
            io_at("record the temporary file", temporary.path())(error)
        };
        return Err(close_after_error(temporary, error));
    }

    if let Err(error) = prepare(
        &mut temporary,
        &mut source,
        expected_size,
        expected_digest,
        &cancelled,
    )
    {
        return Err(close_after_error(temporary, error));
    }
    let publish = match before_publication().map_err(io_at("prepare publication", &path))
        .and_then(|publish| check_cancelled(&cancelled).map(|()| publish))
    {
        Ok(publish) => publish,
        Err(error) => return Err(close_after_error(temporary, error)),
    };
    if !publish {
        return match temporary.keep() {
            Ok(_) => Err(LocalSaveError::PublicationInterrupted),
            Err(error) => Err(close_after_error(error.file,
                io_at("retain the temporary file", &path)(error.error))),
        };
    }

    let persisted = if replace {
        temporary.persist(&path)
    } else {
        temporary.persist_noclobber(&path)
    };
    match persisted {
        Ok(_) => Ok(()),
        Err(error) => {
            let failure = if !replace && error.error.kind() == io::ErrorKind::AlreadyExists {
                LocalSaveError::DestinationExists(path)
            } else {
                io_at("publish the file", &path)(error.error)
            };
            Err(close_after_error(error.file, failure))
        }
    }
}

/// Reads only the exact recorded paths in an ordinary local directory. Presence
/// of identical final bytes provides no information about who wrote them.
pub fn observe_export(path: &Path, id: [u8; 32], size: u64, digest: blake3::Hash) -> ExportObservation {
    let probe = || -> Result<ExportObservation, LocalSaveError> {
        let parent = destination_parent(path)?;
        let name = export_temporary_name(id);
        let temporary = parent.join(&name);
        if names_temporary(path, &name) {
            return Err(LocalSaveError::InvalidDestination(path.into()));
        }
        let final_exists = ordinary_file_exists(path)?;
        if ordinary_file_exists(&temporary)? {
            return Ok(if final_exists { ExportObservation::BothPaths } else { ExportObservation::TemporaryOnly });
        }
        if !final_exists {
            return Ok(ExportObservation::Missing);
        }
        let mut file = fs::File::open(path).map_err(io_at("open the saved file", path))?;
        if file.metadata().map_err(io_at("inspect the saved file", path))?.len() != size {
            return Ok(ExportObservation::Different);
        }
        let mut reader = (&mut file).take(size);
        let mut hasher = blake3::Hasher::new();
        let mut buffer = Zeroizing::new([0; BUFFER_SIZE]);
        loop {
            let count = match reader.read(&mut buffer[..]) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result.map_err(io_at("read the saved file", path))?,
            };
            if count == 0 { break; }
            hasher.update(&buffer[..count]);
        }
        let complete = reader.limit() == 0 && file.read(&mut buffer[..1])
            .map_err(io_at("read the saved file", path))? == 0;
        Ok(if complete && hasher.finalize() == digest {
            ExportObservation::Present
        } else {
            ExportObservation::Different
        })
    };
    probe().unwrap_or(ExportObservation::Unavailable)
}

/// Used after the owner has checked a durable record of successful temporary
/// creation and received a fresh, explicit discard request for that operation.
pub fn discard_export_temporary(path: &Path, id: [u8; 32]) -> Result<(), LocalSaveError> {
    let name = export_temporary_name(id);
    let temporary = destination_parent(path)?.join(&name);
    if names_temporary(path, &name) {
        return Err(LocalSaveError::InvalidDestination(temporary));
    }
    if ordinary_file_exists(&temporary)? {
        fs::remove_file(&temporary).map_err(io_at("remove the temporary file", &temporary))?;
    }
    Ok(())
}

fn names_temporary(path: &Path, name: &str) -> bool {
    path.file_name().and_then(|value| value.to_str()).is_some_and(|value| {
        if cfg!(windows) { value.eq_ignore_ascii_case(name) } else { value == name }
    })
}

fn ordinary_file_exists(path: &Path) -> Result<bool, LocalSaveError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !is_reparse_point(&metadata) => Ok(true),
        Ok(_) => Err(LocalSaveError::InvalidDestination(path.into())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_at("inspect the export path", path)(error)),
    }
}

fn prepare(
    temporary: &mut NamedTempFile,
    source: &mut impl Read,
    expected_size: u64,
    expected_digest: blake3::Hash,
    cancelled: &impl Fn() -> bool,
) -> Result<(), LocalSaveError> {
    let mut buffer = Zeroizing::new([0; BUFFER_SIZE]);
    let path = temporary.path().to_path_buf();
    let file = temporary.as_file_mut();
    let mut remaining = expected_size;
    loop {
        check_cancelled(cancelled)?;
        let count = match source.read(&mut buffer[..]) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result.map_err(LocalSaveError::SourceRead)?,
        };
        if count == 0 {
            if remaining != 0 {
                return Err(LocalSaveError::SizeMismatch {
                    expected: expected_size,
                });
            }
            break;
        }
        remaining = remaining
            .checked_sub(count as u64)
            .ok_or(LocalSaveError::SizeMismatch {
                expected: expected_size,
            })?;
        file.write_all(&buffer[..count])
            .map_err(io_at("write the temporary file", &path))?;
    }

    file.flush()
        .map_err(io_at("flush the temporary file", &path))?;
    file.rewind()
        .map_err(io_at("rewind the temporary file", &path))?;
    let mut digest = blake3::Hasher::new();
    let mut size = 0;
    loop {
        check_cancelled(cancelled)?;
        let count = match file.read(&mut buffer[..]) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result.map_err(io_at("read back the temporary file", &path))?,
        };
        if count == 0 {
            break;
        }
        size += count as u64;
        digest.update(&buffer[..count]);
    }
    if size != expected_size {
        return Err(LocalSaveError::SizeMismatch {
            expected: expected_size,
        });
    }
    if digest.finalize() != expected_digest {
        return Err(LocalSaveError::DigestMismatch);
    }
    file.sync_all()
        .map_err(io_at("sync the temporary file", &path))
}

fn check_cancelled(cancelled: &impl Fn() -> bool) -> Result<(), LocalSaveError> {
    if cancelled() {
        return Err(LocalSaveError::Cancelled);
    }
    Ok(())
}

fn close_after_error(temporary: NamedTempFile, source: LocalSaveError) -> LocalSaveError {
    let path = temporary.path().to_path_buf();
    match temporary.close() {
        Ok(()) => source,
        Err(cleanup_error) => LocalSaveError::Cleanup {
            source: Box::new(source),
            path,
            cleanup_error,
        },
    }
}

fn io_at<'a>(
    operation: &'static str,
    path: &'a Path,
) -> impl FnOnce(io::Error) -> LocalSaveError + 'a {
    move |source| LocalSaveError::Io {
        operation,
        path: path.to_path_buf(),
        source,
    }
}

pub(crate) fn destination_parent(path: &Path) -> Result<&Path, LocalSaveError> {
    let invalid = || LocalSaveError::InvalidDestination(path.to_path_buf());
    let parent = path.parent().ok_or_else(invalid)?;
    let separator = |byte: &u8| *byte == b'/' || cfg!(windows) && *byte == b'\\';
    let raw = path.as_os_str().as_encoded_bytes();
    if !path.is_absolute()
        || path.file_name().is_none()
        || raw.last().is_some_and(separator)
        || raw.contains(&0)
        || raw
            .split(separator)
            .any(|part| matches!(part, b"." | b".."))
    {
        return Err(invalid());
    }
    #[cfg(windows)]
    if !ordinary_windows_path(path) {
        return Err(invalid());
    }
    for ancestor in parent.ancestors() {
        let metadata = fs::symlink_metadata(ancestor)
            .map_err(io_at("inspect the destination directory", ancestor))?;
        if !metadata.is_dir() || is_reparse_point(&metadata) {
            return Err(invalid());
        }
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() || is_reparse_point(&metadata) => Err(invalid()),
        Ok(_) => Ok(parent),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(parent),
        Err(error) => Err(io_at("inspect the destination", path)(error)),
    }
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_: &fs::Metadata) -> bool {
    false
}

#[cfg(windows)]
fn ordinary_windows_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};

    let mut components = path.components();
    if !matches!(components.next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
    {
        return false;
    }
    components.all(|component| {
        let Component::Normal(name) = component else {
            return component == Component::RootDir;
        };
        let name = name.to_string_lossy();
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ');
        let stem = stem.to_ascii_uppercase();
        let device_number = stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"));
        !name.ends_with([' ', '.'])
            && !name.contains(|ch: char| ch <= '\u{001f}' || "<>:\"|?*".contains(ch))
            && !matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            && !matches!(
                device_number,
                Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            )
    })
}

#[cfg(test)]
mod tests;
