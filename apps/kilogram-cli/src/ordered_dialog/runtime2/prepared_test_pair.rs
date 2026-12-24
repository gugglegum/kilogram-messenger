//! Child of the scoped test harness. No user paths, persistent cache, live
//! sessions, shared file handles or cloned roots. Only closed data stores.
use super::*;
use std::path::Path;

pub(in super::super) struct Pair {
    dir: tempfile::TempDir,
    identities: [db::ExpectedOwner; 2],
    generation: [u64; 2],
    route: transport::FreshRoute2,
    manifest: Manifest,
    created: u64,
}

impl Pair {
    pub(in super::super) fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let route = transport::RouteConfig2 {
            policy: kilogram_transport_iroh::RoutePolicy::DirectOnly,
            bind: Some("127.0.0.1:0".parse()?),
            relay: None,
        };
        let mut a = account(&dir.path().join("a"), 11, &route)?;
        let mut b = account(&dir.path().join("b"), 21, &route)?;
        install_pair(&mut a, &mut b, 0, 0, 70)?;
        let expected = |o: &mut Owner2| -> Result<_> {
            let p = o.repository.account_profile()?;
            Ok(db::ExpectedOwner {
                account: p.account,
                claim: p.claim,
            })
        };
        let identities = [expected(&mut a.owner)?, expected(&mut b.owner)?];
        let generation = [
            a.owner.repository.generation(),
            b.owner.repository.generation(),
        ];
        drop((a, b));
        // This manifest lives only inside this test invocation and cannot
        // cross process, source/build, fixture or configuration boundaries.
        let manifest = stores(dir.path(), None)?;
        let created = now()?;
        Ok(Self {
            dir,
            identities,
            manifest,
            created,
            generation,
            route: fixture_loopback_route(&route)?,
        })
    }

    fn open(&self, base: &Path) -> Result<[Owner2; 2]> {
        let load = |i: usize, side: &str| -> Result<_> {
            let mut repo = db::RuntimeRepository::open(
                StateDirectoryLock::acquire(base.join(side).join("data"))?,
                self.identities[i],
                db::Config::default(),
            )?;
            ensure!(repo.generation() == self.generation[i]);
            let slots = repo.registered_context_slots()?;
            ensure!(slots.len() == 2 && repo.group_records()?.is_empty());
            for &c in &slots {
                let snapshot = repo.snapshot(c)?;
                ensure!(snapshot.head.phase == 0 && !snapshot.head.active);
                let (begin, end) = wire::ParsedConsent2::parse(&snapshot.spec.consent)?.interval();
                ensure!((begin..end).contains(&now()?));
                ensure!(
                    snapshot.spec.own_locator.is_none() && snapshot.spec.peer_locator.is_none()
                );
                ensure!(repo.relationship_ready(c)? && repo.counts(c)?.sources == 0);
            }
            let mut owner = Owner2::new(repo, self.route.clone(), slots)?;
            owner.recover()?;
            Ok(owner)
        };
        Ok([load(0, "a")?, load(1, "b")?])
    }

    fn valid(&self, wall: u64) -> Result<()> {
        ensure!(
            wall >= self.created && wall - self.created < 600,
            "Prepared pair expired"
        );
        Ok(())
    }

    pub(in super::super) async fn offline(
        &mut self,
        run: impl AsyncFnOnce([Owner2; 2]) -> Result<()>,
    ) -> Result<()> {
        self.valid(now()?)?;
        let copy = tempfile::tempdir()?;
        ensure!(
            stores(self.dir.path(), Some(copy.path()))? == self.manifest,
            "Template changed"
        );
        ensure!(
            stores(copy.path(), None)? == self.manifest,
            "Branch changed"
        );
        run(self.open(copy.path())?).await?;
        copy.close()?;
        ensure!(stores(self.dir.path(), None)? == self.manifest);
        Ok(())
    }

    pub(in super::super) fn check_refusals(self) -> Result<()> {
        ensure!(self.valid(self.created + 600).is_err());
        let copy = tempfile::tempdir()?;
        ensure!(stores(self.dir.path(), Some(copy.path()))? == self.manifest);
        let file = self.manifest.keys().next().context("Empty branch")?;
        std::fs::OpenOptions::new()
            .append(true)
            .open(copy.path().join(file))?
            .write_all(&[1])?;
        ensure!(stores(copy.path(), None)? != self.manifest);
        ensure!(stores(self.dir.path(), None)? == self.manifest);
        Ok(())
    }

    pub(in super::super) async fn live(self) -> Result<Accounts> {
        self.valid(now()?)?;
        ensure!(stores(self.dir.path(), None)? == self.manifest);
        let mut owners = self.open(self.dir.path())?;
        let mut actors = Accounts {
            handles: Vec::new(),
            threads: Vec::new(),
            tasks: Vec::new(),
            stops: Vec::new(),
            resources: Vec::new(),
            endpoints: Vec::new(),
            _dir: self.dir,
        };
        for (i, owner) in owners.iter_mut().enumerate() {
            owner.start_files(&actors._dir.path().join(["a", "b"][i]))?;
            owner.account_network_requested = true;
            owner.diagnostics = Arc::new(diagnostics::Counters::contacts(true));
            let endpoint =
                transport::bind_account_revisions(&self.route, false, false, true, true).await?;
            // Announce exactly the capabilities installed in this fixture.
            let replies = owner.repository.replies_layout()?.upgrade.is_some();
            let reactions = owner.repository.reactions_layout()?.upgrade.is_some();
            transport::enable_scoped_identity(&endpoint, false, false, true, true, replies, reactions);
            actors.endpoints.push(endpoint);
        }
        // One primary lane suffices for both send directions and all file/room cases.
        let c = db::scoped_context_at(0).context("First lane")?;
        for i in [0, 1] {
            let locator =
                owners[i].rotate_locator(c, [120 + i as u8; 32], &actors.endpoints[i].addr())?;
            owners[1 - i].import_locator(c, locator)?;
        }
        for (i, owner) in owners.into_iter().enumerate() {
            actors.resources.push(owner.resources.clone());
            let (handle, thread) = owner_thread(owner)?;
            let (stop, stopping) = tokio::sync::watch::channel(false);
            let mut tasks = tokio::task::JoinSet::new();
            start_transport(
                &mut tasks,
                &handle,
                &actors.endpoints[i],
                None,
                &[c],
                None,
                stopping,
            );
            actors.handles.push(handle);
            actors.threads.push(thread);
            actors.tasks.push(tasks);
            actors.stops.push(stop);
        }
        Ok(actors)
    }
}

use std::io::Write;
type Manifest = std::collections::BTreeMap<std::path::PathBuf, blake3::Hash>;

fn stores(base: &Path, destination: Option<&Path>) -> Result<Manifest> {
    let mut manifest = Manifest::new();
    for side in ["a", "b"] {
        let path = Path::new(side).join("data");
        let _guard = StateDirectoryLock::acquire(base.join(&path))?;
        if let Some(to) = destination {
            std::fs::create_dir(to.join(side))?;
        }
        walk(base, &path, destination, &mut manifest, 0)?;
    }
    Ok(manifest)
}

fn walk(
    base: &Path,
    path: &Path,
    destination: Option<&Path>,
    manifest: &mut Manifest,
    depth: u8,
) -> Result<()> {
    use std::fs;
    ensure!(depth < 8);
    if let Some(to) = destination {
        fs::create_dir(to.join(path))?;
    }
    for item in fs::read_dir(base.join(path))? {
        let item = item?;
        if depth == 0 && item.file_name() == ".kilogram-state.lock" {
            continue;
        }
        let meta = fs::symlink_metadata(item.path())?;
        ensure!(!meta.is_symlink());
        #[cfg(windows)]
        ensure!(std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 == 0);
        let relative = path.join(item.file_name());
        if meta.is_dir() {
            walk(base, &relative, destination, manifest, depth + 1)?;
        } else {
            ensure!(meta.is_file());
            let mut input = fs::File::open(item.path())?;
            let mut hash = blake3::Hasher::new();
            ensure!(std::io::copy(&mut input, &mut hash)? == meta.len());
            if let Some(to) = destination {
                let mut output = fs::File::create_new(to.join(&relative))?;
                std::io::Seek::rewind(&mut input)?;
                ensure!(std::io::copy(&mut input, &mut output)? == meta.len());
            }
            ensure!(manifest.insert(relative, hash.finalize()).is_none());
        }
    }
    Ok(())
}
