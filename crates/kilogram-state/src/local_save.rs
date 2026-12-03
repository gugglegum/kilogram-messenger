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

#[derive(Debug, Error)]
pub enum LocalSaveError {
    #[error("Unsupported save destination {0:?}")]
    InvalidDestination(PathBuf),
    #[error("Save destination already exists: {0:?}")]
    DestinationExists(PathBuf),
    #[error("Save cancelled")]
    Cancelled,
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
    mut source: impl Read,
    expected_size: u64,
    expected_digest: blake3::Hash,
    destination: SaveDestination,
    cancelled: impl Fn() -> bool,
) -> Result<(), LocalSaveError> {
    let (path, replace) = match destination {
        SaveDestination::CreateNew(path) => (path, false),
        SaveDestination::ConfirmedReplace(path) => (path, true),
    };
    check_cancelled(&cancelled)?;
    let parent = destination_parent(&path)?;
    let mut temporary =
        NamedTempFile::new_in(parent).map_err(io_at("create the temporary file", parent))?;

    if let Err(error) = prepare(
        &mut temporary,
        &mut source,
        expected_size,
        expected_digest,
        &cancelled,
    )
    .and_then(|()| check_cancelled(&cancelled))
    {
        return Err(close_after_error(temporary, error));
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
