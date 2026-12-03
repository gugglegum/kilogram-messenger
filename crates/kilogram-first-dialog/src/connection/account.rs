//! Account variant of the existing on-demand owned runtime session. It reuses
//! the same bounded drains, ordinary shutdown and retained descriptor rule.
use super::*;
use kilogram_runtime_ipc::account3::{Client3, Profile3Document};

pub struct AccountSession {
    child: Child,
    drains: Vec<Drain>,
    pub client: Option<Client3>,
    pub profile: Profile3Document,
    rt: tokio::runtime::Runtime,
    finished: bool,
}
impl AccountSession {
    pub fn start(doc: Profile3Document, exe: &Path, cancel: Arc<AtomicBool>) -> Result<Self> {
        doc.validate()?;
        crate::account::verify_receipt(&doc.public)?;
        crate::connection::validate_public_path(
            &doc.home,
            &doc.public.state_dir,
            &doc.public.account_root_dir,
            &doc.ipc_file,
        )?;
        // Fixed public account directory, outside state and Root. No adoption.
        fs::create_dir_all(doc.home.join("account-connection"))?;
        ensure!(
            fs::canonicalize(doc.home.join("account-connection"))?
                == doc.home.join("account-connection"),
            "Account connection directory escaped"
        );
        let path = doc.home.join("account-connection/profile.json");
        model::write(&path, &serde_json::to_vec_pretty(&doc)?, path.try_exists()?)?;
        let before = if doc.ipc_file.try_exists()? {
            let d = RuntimeIpcDescriptor::load(&doc.ipc_file)?;
            ensure!(
                d.account_id() == doc.public.account_id && d.device_id() == doc.public.device_id,
                "Previous account descriptor identity conflict"
            );
            Some(d)
        } else {
            None
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let mut command = Command::new(exe);
        command
            .args(["ordered", "account-run", "--profile-file"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_4000);
        }
        ensure!(!cancel.load(Ordering::Acquire), "Account launch cancelled");
        let child = command.spawn()?;
        let mut session = Self {
            child,
            drains: Vec::with_capacity(2),
            client: None,
            profile: doc,
            rt,
            finished: false,
        };
        let result = (|| {
            session.drains.push(Drain::start(
                session.child.stdout.take().context("Account stdout")?,
            )?);
            session.drains.push(Drain::start(
                session.child.stderr.take().context("Account stderr")?,
            )?);
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                ensure!(!cancel.load(Ordering::Acquire), "Account launch cancelled");
                ensure!(
                    session.child.try_wait()?.is_none(),
                    "Account runtime exited during startup"
                );
                ensure!(Instant::now() < deadline, "Account local IPC deadline");
                ensure!(
                    session
                        .drains
                        .iter()
                        .all(|d| !d.failed.load(Ordering::Acquire)),
                    "Account runtime pipe failed"
                );
                if let Ok(descriptor) = RuntimeIpcDescriptor::load(&session.profile.ipc_file)
                    && before.as_ref() != Some(&descriptor)
                {
                    let client = Client3::new(
                        descriptor,
                        session.profile.public.account_id,
                        session.profile.public.device_id,
                    )?;
                    let status = cancellable(
                        &session.rt,
                        &cancel,
                        client.command(serde_json::json!({"op":"catalogue"})),
                    )?;
                    ensure!(
                        status["pid"] == session.child.id()
                            && status["account"]
                                == artifact::hex(session.profile.public.account_id.as_bytes())
                            && status["device"]
                                == artifact::hex(session.profile.public.device_id.as_bytes())
                            && status["claim"] == session.profile.public.claim,
                        "Fresh owned account identity"
                    );
                    session.client = Some(client);
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(primary) = result {
            let stop = session.finish();
            return Err(primary.context(format!("Account startup cleanup: {stop:?}")));
        }
        Ok(session)
    }
    pub fn pid(&self) -> u32 {
        self.child.id()
    }
    pub fn check(&mut self) -> Result<()> {
        ensure!(
            !self.finished && self.child.try_wait()?.is_none(),
            "Owned account stopped"
        );
        ensure!(
            self.drains
                .iter()
                .all(|d| !d.failed.load(Ordering::Acquire)),
            "Account pipe failed"
        );
        Ok(())
    }
    pub fn finish(&mut self) -> Stop {
        let mut ack = false;
        let mut conflict = false;
        if let Some(client) = &self.client {
            conflict = !RuntimeIpcDescriptor::load(&self.profile.ipc_file)
                .is_ok_and(|d| &d == client.descriptor());
            if self.child.try_wait().is_ok_and(|s| s.is_none()) {
                // Always address our retained descriptor, even if a foreign file appeared.
                ack = self.rt.block_on(client.shutdown()).is_ok();
            }
        }
        self.client = None;
        let mut exit = wait_owned(&mut self.child, Duration::from_secs(10))
            .ok()
            .flatten();
        let forced = exit.is_none();
        if forced {
            let _ = self.child.kill();
            exit = wait_owned(&mut self.child, Duration::from_secs(5))
                .ok()
                .flatten();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.drains.iter().any(|d| !d.eof.load(Ordering::Acquire))
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }
        let eof = self.drains.len() == 2
            && self
                .drains
                .iter()
                .all(|d| d.eof.load(Ordering::Acquire) && !d.failed.load(Ordering::Acquire));
        for drain in &mut self.drains {
            drain.join();
        }
        self.finished = exit.is_some();
        Stop {
            graceful: ack
                && !conflict
                && !forced
                && exit.as_ref().is_some_and(|s| s.success())
                && eof,
            forced,
            reaped: exit.is_some(),
            exit: exit.and_then(|s| s.code()),
            eof,
        }
    }
}
#[cfg(all(test, windows))]
impl AccountSession {
    /// Only THIS retained disposable child can be targeted; no PID lookup or
    /// installed/replacement actor is admitted by the qualification seam.
    pub(crate) fn crash_disposable_draft_runtime(&mut self) -> Result<Stop> {
        let expected = std::path::PathBuf::from(
            std::env::var_os("KILOGRAM_DRAFT_RUNTIME_PROFILE")
                .context("Explicit disposable draft profile required")?,
        )
        .canonicalize()?;
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.tmp/usable-peer-chat")
            .canonicalize()?;
        let relative = expected.strip_prefix(root)?;
        ensure!(
            expected == self.profile.home
                && relative
                    .components()
                    .next()
                    .is_some_and(|c| c.as_os_str().to_string_lossy().starts_with("gui-public-")),
            "Own draft runtime scope"
        );
        self.check()?;
        self.child.kill()?;
        let stop = self.finish();
        ensure!(
            !stop.graceful
                && !stop.forced
                && stop.reaped
                && stop.eof
                && stop.exit.is_some_and(|code| code != 0),
            "Expected crash resource receipt {stop:?}"
        );
        Ok(stop)
    }
}
impl Drop for AccountSession {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.finish();
        }
    }
}
