use super::*;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

const FINAL: &str = "state.dpapi";
fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            ensure!(!m.file_type().is_symlink(), "Composer symlink refused");
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    m.file_attributes() & 0x400 == 0,
                    "Composer reparse point refused"
                );
            }
            Ok(Some(m))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn directory(path: &Path) -> Result<()> {
    ensure!(
        metadata(path)?.is_some_and(|m| m.is_dir()) && fs::canonicalize(path)? == path,
        "Composer directory binding"
    );
    Ok(())
}
fn stage(name: &str) -> bool {
    name.strip_prefix("draft-")
        .and_then(|s| s.strip_suffix(".dpapi.tmp"))
        .is_some_and(|s| s.len() == 12 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}
pub(super) fn check(binding: &ProfileBinding) -> Result<(PathBuf, usize)> {
    binding.validate()?;
    directory(&binding.home)?;
    directory(&binding.workspace)?;
    let dir = binding.home.join("composer");
    directory(&dir)?;
    let mut stages = 0;
    for entry in fs::read_dir(&dir)?.take(5) {
        let entry = entry?;
        let name = entry.file_name();
        let m = metadata(&entry.path())?.context("Composer entry missing")?;
        ensure!(
            m.is_file() && m.len() <= FILE_CAP as u64,
            "Composer bounded file"
        );
        if name == FINAL {
            continue;
        }
        ensure!(
            name.to_str().is_some_and(stage),
            "Unknown composer entry; preserve files"
        );
        stages += 1;
    }
    ensure!(
        stages <= 2,
        "Composer abandoned stage capacity; preserve files"
    );
    Ok((dir, stages))
}
pub(super) struct Storage {
    pub binding: ProfileBinding,
    pub descriptor: Descriptor,
    #[cfg(test)]
    pub fault: std::cell::Cell<Option<Fault>>,
    #[cfg(test)]
    read_failures: std::cell::Cell<u8>,
}
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fault {
    AfterProtect,
    AfterStage,
    BeforePublish,
    AfterPublish,
    AfterPublishUnreadable,
}
impl Storage {
    pub fn new(binding: ProfileBinding, descriptor: Descriptor) -> Self {
        Self {
            binding,
            descriptor,
            #[cfg(test)]
            fault: std::cell::Cell::new(None),
            #[cfg(test)]
            read_failures: std::cell::Cell::new(0),
        }
    }
    pub fn read(&self) -> Result<Document> {
        #[cfg(test)]
        if self.read_failures.get() > 0 {
            self.read_failures.set(self.read_failures.get() - 1);
            anyhow::bail!("Injected composer readback unavailable");
        }
        let (dir, _) = check(&self.binding)?;
        let path = dir.join(FINAL);
        let m = metadata(&path)?.context("Ready composer missing; preserve profile")?;
        ensure!(
            m.is_file() && m.len() <= FILE_CAP as u64,
            "Composer file bound"
        );
        let sealed = crate::model::read(&path, FILE_CAP)?;
        let raw = zeroize::Zeroizing::new(send_intent::unprotect(&sealed)?);
        ensure!(raw.len() <= PLAIN_CAP, "Composer plaintext bound");
        let doc: Document = serde_json::from_slice(&raw)
            .map_err(|_| anyhow::anyhow!("Composer encoding unavailable; preserve file"))?;
        doc.validate(&self.binding, &self.descriptor)?;
        Ok(doc)
    }
    pub fn write(&self, doc: &Document, new: bool) -> Result<()> {
        doc.validate(&self.binding, &self.descriptor)?;
        let raw = zeroize::Zeroizing::new(
            serde_json::to_vec(doc).map_err(|_| anyhow::anyhow!("Composer encoding failed"))?,
        );
        ensure!(raw.len() <= PLAIN_CAP, "Composer plaintext bound");
        let sealed = send_intent::protect(&raw)?;
        ensure!(
            !sealed.is_empty() && sealed.len() <= FILE_CAP,
            "Composer protected bound"
        );
        #[cfg(test)]
        self.fail(Fault::AfterProtect)?;
        let (dir, stages) = check(&self.binding)?;
        ensure!(stages < 2, "Composer stage capacity; preserve files");
        let mut temp = tempfile::Builder::new()
            .prefix("draft-")
            .suffix(".dpapi.tmp")
            .rand_bytes(12)
            .tempfile_in(&dir)?;
        let staged = (|| -> Result<()> {
            temp.write_all(&sealed)?;
            temp.as_file().sync_all()?;
            #[cfg(test)]
            {
                self.fail(Fault::AfterStage)?;
                self.fail(Fault::BeforePublish)?;
            }
            Ok(())
        })();
        if let Err(e) = staged {
            let _preserved = temp.keep();
            return Err(e);
        }
        let publish = if new {
            temp.persist_noclobber(dir.join(FINAL))
        } else {
            temp.persist(dir.join(FINAL))
        };
        if let Err(e) = publish {
            let primary = e.error;
            let _preserved = e.file.keep();
            return Err(primary.into());
        }
        #[cfg(test)]
        {
            self.fail(Fault::AfterPublish)?;
            if self.fault.get() == Some(Fault::AfterPublishUnreadable) {
                self.fault.set(None);
                self.read_failures.set(1);
                anyhow::bail!("Injected lost publication reply and unavailable readback");
            }
        }
        ensure!(self.read()? == *doc, "Composer publication unconfirmed");
        Ok(())
    }
    #[cfg(test)]
    fn fail(&self, f: Fault) -> Result<()> {
        if self.fault.get() == Some(f) {
            self.fault.set(None);
            anyhow::bail!("Injected composer IO boundary failure")
        }
        Ok(())
    }
}
pub(super) fn initialize(
    binding: &ProfileBinding,
    descriptor: &Descriptor,
    doc: &Document,
) -> Result<()> {
    directory(&binding.home)?;
    directory(&binding.workspace)?;
    let dir = binding.home.join("composer");
    if metadata(&dir)?.is_none() {
        fs::create_dir(&dir)?;
    }
    let store = Storage::new(binding.clone(), descriptor.clone());
    if metadata(&dir.join(FINAL))?.is_some() {
        let actual = store.read()?;
        ensure!(
            actual.generation == 1
                && actual.originals == doc.originals
                && actual.slots.len() == 1
                && actual.slots.values().all(|s| s.text.is_empty()),
            "Interrupted composer initialization changed"
        );
    } else {
        match store.write(doc, true) {
            Ok(()) => {}
            Err(primary) => match store.read() {
                Ok(actual) if actual == *doc => {}
                _ => return Err(primary),
            },
        }
    }
    Ok(())
}

/// A checked full predecessor and exact successor; unknown state is never
/// rewritten from an older in-memory snapshot.
pub(super) struct Writer {
    pub storage: Storage,
    pub doc: Document,
    pub blocked: bool,
    uncertain: Option<Document>,
}
impl Writer {
    pub fn open(storage: Storage) -> Result<Self> {
        let doc = storage.read()?;
        Ok(Self {
            storage,
            doc,
            blocked: false,
            uncertain: None,
        })
    }
    /// Only the exact retained predecessor or the exact attempted successor can
    /// resolve an uncertain publication. An unrelated valid file stays refused.
    pub fn reconcile(&mut self) -> Result<()> {
        let actual = self.storage.read()?;
        if actual == self.doc {
            self.blocked = false;
            self.uncertain = None;
            return Ok(());
        }
        if self.uncertain.as_ref() == Some(&actual) {
            self.doc = actual;
            self.blocked = false;
            self.uncertain = None;
            return Ok(());
        }
        self.blocked = true;
        anyhow::bail!("Composer state differs from retained operation; preserve files")
    }
    pub fn update<T>(&mut self, apply: impl FnOnce(&mut Document) -> Result<T>) -> Result<T> {
        ensure!(!self.blocked, "Composer outcome unknown; preserve file");
        match self.storage.read() {
            Ok(current) if current == self.doc => {}
            _ => {
                self.blocked = true;
                anyhow::bail!("Composer predecessor changed/unreadable; preserve file")
            }
        }
        let mut next = self.doc.clone();
        let result = apply(&mut next)?;
        if next == self.doc {
            return Ok(result);
        }
        next.generation = next
            .generation
            .checked_add(1)
            .context("Composer generation exhausted")?;
        next.operation = token()?;
        match self.storage.write(&next, false) {
            Ok(()) => {
                self.doc = next;
                Ok(result)
            }
            Err(primary) => match self.storage.read() {
                Ok(actual) if actual == next => {
                    self.doc = next;
                    Ok(result)
                }
                Ok(actual) if actual == self.doc => Err(primary),
                _ => {
                    self.blocked = true;
                    self.uncertain = Some(next);
                    Err(primary.context("Composer publication outcome unknown; preserve files"))
                }
            },
        }
    }
}
