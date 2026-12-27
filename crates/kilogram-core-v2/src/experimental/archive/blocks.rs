//! Every immutable block has its own file in a profile-owned directory.
//! Only the authenticated root assigns ordinals. No directory enumeration
//! is needed for startup or to retire the previous version of one block.
use super::*;
use std::io::{Read, Write};
use std::path::PathBuf;

const MAX_NEW_BLOCKS: u64 = 128;

pub(super) struct Sidecar {
    pub counts: Arc<crate::experimental::store_io::Counts>,
    dir: PathBuf,
}

impl Sidecar {
    pub fn open(path: &Path, access: Access, root: Root) -> Result<Self> {
        let mut name = path.as_os_str().to_owned();
        name.push(".kga");
        let dir = PathBuf::from(name);
        if access == Access::Create {
            std::fs::create_dir(&dir)?;
        }
        ensure!(
            dir.symlink_metadata()?.is_dir(),
            "missing archive directory"
        );
        let part = Self {
            counts: Arc::default(),
            dir,
        };
        ensure!(
            root.end
                .checked_sub(root.first_new)
                .is_some_and(|n| n <= MAX_NEW_BLOCKS),
            "invalid block interval"
        );
        if let Some(last) = root.last {
            ensure!(
                last.at.checked_add(1) == Some(root.end)
                    && part.read_path(last.at)?.symlink_metadata()?.len() == u64::from(last.size),
                "missing archive suffix"
            );
        } else {
            ensure!(root.end == 0, "missing last block");
        }
        if access != Access::Browse {
            part.publish(root)?;
            // Unpublished names can still belong to the authenticated hot tail.
        }
        Ok(part)
    }

    fn path(&self, n: u64) -> PathBuf {
        self.dir.join(format!("{n:016x}.block"))
    }

    fn pending(&self, n: u64) -> PathBuf {
        self.path(n).with_extension("pending")
    }

    fn read_path(&self, n: u64) -> Result<PathBuf> {
        let path = self.path(n);
        Ok(if path.try_exists()? {
            path
        } else {
            self.pending(n)
        })
    }

    // Only the committed root authorizes moving staged files into the live
    // namespace. The last rename completes the entire ordered interval.
    pub fn publish(&self, root: Root) -> Result<()> {
        if root.first_new < root.end && !self.path(root.end - 1).try_exists()? {
            for n in root.first_new..root.end {
                if !self.path(n).try_exists()? {
                    std::fs::rename(self.pending(n), self.path(n))?;
                }
            }
        }
        self.reap(root)
    }

    // The writer uses create_new in strictly increasing order. Unpublished
    // blocks form a single bounded run. Remove from the end so a second
    // interruption preserves the same invariant.
    pub fn rollback(&self, end: u64) -> Result<()> {
        let mut count = 0;
        while count < MAX_NEW_BLOCKS {
            let Some(n) = end.checked_add(count) else {
                break;
            };
            if !self.pending(n).try_exists()? {
                break;
            }
            count += 1;
        }
        for i in (0..count).rev() {
            std::fs::remove_file(self.pending(end + i))?;
        }
        Ok(())
    }

    pub fn reap(&self, root: Root) -> Result<()> {
        if let Some(old) = root.retired {
            ensure!(old.at < root.end.saturating_sub(1), "invalid retired block");
            let path = self.path(old.at);
            if path.try_exists()? {
                self.read(old)?;
                std::fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    pub fn read(&self, link: Link) -> Result<Vec<u8>> {
        ensure!(
            (44..=MAX_RECORD).contains(&(link.size as usize)),
            "invalid block size"
        );
        let path = self.read_path(link.at)?;
        ensure!(path.symlink_metadata()?.is_file(), "invalid archive object");
        let mut file = File::open(path)?;
        ensure!(
            file.metadata()?.len() == u64::from(link.size),
            "wrong archive size"
        );
        let mut bytes = vec![0; link.size as usize];
        file.read_exact(&mut bytes)?;
        ensure!(
            blake3::hash(&bytes).as_bytes() == &link.hash,
            "wrong archive block"
        );
        Ok(bytes)
    }

    pub fn put(&self, base: u64, out: &mut Append, bytes: &[u8]) -> Result<Link> {
        let at = out.end;
        ensure!(at - base < MAX_NEW_BLOCKS, "too many blocks in one cut");
        let end = at.checked_add(1).context("archive overflow")?;
        ensure!(!self.path(at).try_exists()?, "archive block collision");
        let mut file = File::create_new(self.pending(at))?;
        let mut rest = bytes;
        while !rest.is_empty() {
            let n = file.write(rest)?;
            ensure!(n > 0, "short archive write");
            self.counts.write(n);
            rest = &rest[n..];
        }
        file.sync_all()?;
        self.counts.sync();
        let link = Link {
            at,
            size: bytes.len() as u32,
            hash: *blake3::hash(bytes).as_bytes(),
        };
        out.end = end;
        out.written += bytes.len() as u64;
        out.last = Some(link);
        Ok(link)
    }
}
