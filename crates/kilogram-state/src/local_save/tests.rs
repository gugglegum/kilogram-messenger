use std::{cell::Cell, io::Cursor};

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn recorded_save_checks_exact_paths_and_discards_only_its_temporary() -> TestResult {
    let directory = tempfile::tempdir()?;
    let destination = directory.path().join("final.txt");
    let id = [1; 32];
    let temporary = directory.path().join(export_temporary_name(id));
    let expected = b"complete new file";
    let size = expected.len() as u64;
    let digest = blake3::hash(expected);
    let observe = || observe_export(&destination, id, size, digest);
    let recorded = Cell::new(false);
    let old = b"complete old file";

    assert_eq!(observe(), ExportObservation::Missing);
    fs::write(&destination, old)?;
    assert_eq!(observe(), ExportObservation::Different);
    let result = save_recorded_local_file(
        expected.as_slice(),
        size,
        digest,
        SaveDestination::ConfirmedReplace(destination.clone()),
        id,
        || {
            assert_eq!(fs::metadata(&temporary)?.len(), 0);
            assert_eq!(fs::read(&destination)?, old);
            recorded.set(true);
            Ok(())
        },
        || {
            assert!(recorded.get());
            assert_eq!(fs::read(&temporary)?, expected);
            Ok(false)
        },
        || false,
    );
    assert!(matches!(result, Err(LocalSaveError::PublicationInterrupted)));
    assert_eq!(observe(), ExportObservation::BothPaths);
    assert_eq!(fs::read(&destination)?, old);
    assert_eq!(fs::read(&temporary)?, expected);

    // A name collision cannot register, overwrite or discard the old temp.
    let other = directory.path().join("other.txt");
    assert!(save_recorded_local_file(
        expected.as_slice(), size, digest, SaveDestination::CreateNew(other.clone()),
        id, || panic!("existing path must not be registered"), || Ok(true), || false,
    ).is_err());
    assert!(!other.exists());
    assert_eq!(fs::read(&temporary)?, expected);

    fs::remove_file(&destination)?;
    assert_eq!(observe(), ExportObservation::TemporaryOnly);
    discard_export_temporary(&destination, id)?;
    assert_eq!(observe(), ExportObservation::Missing);

    save_recorded_local_file(
        expected.as_slice(), size, digest, SaveDestination::CreateNew(destination.clone()),
        id, || Ok(()), || Ok(true), || false,
    )?;
    assert_eq!(observe(), ExportObservation::Present);
    assert_only_file(&destination, expected)?;
    Ok(())
}

fn assert_only_file(path: &Path, expected: &[u8]) -> io::Result<()> {
    let bytes = fs::read(path)?;
    assert_eq!(bytes, expected);
    assert_eq!(blake3::hash(&bytes), blake3::hash(expected));
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let entries = fs::read_dir(directory)?.collect::<io::Result<Vec<_>>>()?;
    assert_eq!(entries.len(), 1);
    Ok(())
}

#[test]
fn creates_empty_binary_and_multichunk_files_with_unicode_names() -> TestResult {
    let large: Vec<_> = (0..=255).cycle().take(3 * BUFFER_SIZE + 17).collect();
    for (name, bytes) in [
        ("пустой.txt", &[][..]),
        ("файл.bin", &[0, 255, 13, 10, 0x80]),
        ("résumé-資料.bin", large.as_slice()),
    ] {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join(name);
        save_local_file(
            Cursor::new(bytes),
            bytes.len() as u64,
            blake3::hash(bytes),
            SaveDestination::CreateNew(path.clone()),
            || false,
        )?;
        assert_only_file(&path, bytes)?;
    }
    Ok(())
}

#[test]
fn existing_file_requires_confirmation_and_is_then_replaced_in_full() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("versions.bin");
    let v1 = vec![0x97; 2 * BUFFER_SIZE];
    let v2 = b"V2\0\xff";
    fs::write(&path, &v1)?;

    assert!(matches!(
        save_local_file(&v2[..], v2.len() as u64, blake3::hash(v2),
            SaveDestination::CreateNew(path.clone()), || false),
        Err(LocalSaveError::DestinationExists(conflict)) if conflict == path,
    ));
    assert_only_file(&path, &v1)?;

    save_local_file(
        Cursor::new(v2),
        v2.len() as u64,
        blake3::hash(v2),
        SaveDestination::ConfirmedReplace(path.clone()),
        || {
            assert_eq!(fs::read(&path).ok().as_deref(), Some(v1.as_slice()));
            false
        },
    )?;
    assert_only_file(&path, v2)?;
    Ok(())
}

struct FailingRead;

impl Read for FailingRead {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("injected source read failure"))
    }
}

#[test]
fn failed_preparation_preserves_the_previous_file_and_cleans_the_temp() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("versions.bin");
    let v1 = b"previous contents";
    let v2 = vec![0x84; BUFFER_SIZE + 1];
    fs::write(&path, v1)?;

    let replacement = || SaveDestination::ConfirmedReplace(path.clone());
    let expected_size = v2.len() as u64;
    let expected_digest = blake3::hash(&v2);
    assert!(matches!(
        save_local_file(
            Cursor::new(&v2[..BUFFER_SIZE]).chain(FailingRead),
            expected_size,
            expected_digest,
            replacement(),
            || false,
        ),
        Err(LocalSaveError::SourceRead(error)) if error.to_string() == "injected source read failure",
    ));
    assert_only_file(&path, v1)?;

    for incorrect_size in [expected_size - 1, expected_size + 1] {
        assert!(matches!(
            save_local_file(v2.as_slice(), incorrect_size, expected_digest, replacement(), || false),
            Err(LocalSaveError::SizeMismatch { expected }) if expected == incorrect_size,
        ));
        assert_only_file(&path, v1)?;
    }

    assert!(matches!(
        save_local_file(
            v2.as_slice(),
            expected_size,
            blake3::hash(v1),
            replacement(),
            || false
        ),
        Err(LocalSaveError::DigestMismatch),
    ));
    assert_only_file(&path, v1)?;
    Ok(())
}

#[test]
fn cancellation_after_streaming_leaves_the_previous_file_and_cleans_the_temp() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("versions.bin");
    let v1 = b"V1";
    let v2 = vec![0x75; 2 * BUFFER_SIZE + 6];
    fs::write(&path, v1)?;
    let reached_eof = Cell::new(false);
    let reader = ReadWithEof {
        source: v2.as_slice(),
        reached_eof: &reached_eof,
    };

    assert!(matches!(
        save_local_file(
            reader,
            v2.len() as u64,
            blake3::hash(&v2),
            SaveDestination::ConfirmedReplace(path.clone()),
            || reached_eof.get()
        ),
        Err(LocalSaveError::Cancelled),
    ));
    assert!(reached_eof.get());
    assert_only_file(&path, v1)?;
    Ok(())
}

struct ReadWithEof<'a, R> {
    source: R,
    reached_eof: &'a Cell<bool>,
}

impl<R: Read> Read for ReadWithEof<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.source.read(buffer)?;
        if count == 0 {
            self.reached_eof.set(true);
        }
        Ok(count)
    }
}

#[test]
fn rejects_invalid_destinations_and_reports_a_missing_parent() -> TestResult {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let paths = [
        root.to_path_buf(),
        root.join("..").join("escape.bin"),
        root.join("nul\0.bin"),
    ];
    for path in paths {
        assert!(matches!(
            save_local_file(
                &[][..],
                0,
                blake3::hash(b""),
                SaveDestination::CreateNew(path),
                || false
            ),
            Err(LocalSaveError::InvalidDestination(_)),
        ));
    }
    assert!(matches!(
        save_local_file(&[][..], 0, blake3::hash(b""),
            SaveDestination::CreateNew(root.join("missing").join("file.bin")), || false),
        Err(LocalSaveError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound,
    ));
    assert!(fs::read_dir(root)?.next().is_none());
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_rejects_nonordinary_paths() -> TestResult {
    let directory = tempfile::tempdir()?;
    let paths = [
        PathBuf::from(r"\\server\share\file.bin"),
        PathBuf::from(r"\\.\C:\file.bin"),
        directory.path().join("file.bin:stream"),
        directory.path().join("NUL.txt"),
        directory.path().join("COM¹.txt"),
    ];
    for path in paths {
        assert!(matches!(
            save_local_file(
                &[][..],
                0,
                blake3::hash(b""),
                SaveDestination::CreateNew(path),
                || false
            ),
            Err(LocalSaveError::InvalidDestination(_)),
        ));
    }
    assert!(fs::read_dir(directory.path())?.next().is_none());
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_reports_failed_publication_when_the_previous_file_is_open_without_delete_sharing()
-> TestResult {
    use std::os::windows::fs::OpenOptionsExt;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("versions.bin");
    let v1 = b"V1";
    let v2 = b"longer version V2";
    fs::write(&path, v1)?;
    const FILE_SHARE_READ: u32 = 1;
    let open_v1 = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)?;

    assert!(matches!(
        save_local_file(&v2[..], v2.len() as u64, blake3::hash(v2),
            SaveDestination::ConfirmedReplace(path.clone()), || false),
        Err(LocalSaveError::Io { operation: "publish the file", path: failed_path, .. }) if failed_path == path,
    ));
    drop(open_v1);
    assert_only_file(&path, v1)?;
    Ok(())
}
