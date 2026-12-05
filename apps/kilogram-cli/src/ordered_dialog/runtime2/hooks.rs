//! Debug verification controls. They delay/kill real operations; they create no native records.
use super::*;
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Schedule2 {
    pub slot: Option<u8>,
    pub pause: Option<String>,
    pub clock: Option<u64>,
    #[serde(default)]
    pub clock_failure: bool,
    #[serde(default)]
    pub disable_ack: bool,
    #[serde(default)]
    pub suspend_prefix: bool,
    #[serde(default)]
    pub hold_ordinals: Vec<u64>,
    pub hold_lane: Option<u8>,
    #[serde(default)]
    pub hold_window64: bool,
    #[serde(default)]
    pub suspend_live: bool,
    pub pause_prefix_page: Option<u64>,
    #[serde(default)]
    pub authority_read_failure: bool,
    #[serde(default)]
    pub operational_after_trial: bool,
    pub operational_after_trial_number: Option<u8>,
    #[serde(default)]
    pub suspend_drain: bool,
    pub lease_seconds: Option<u64>,
    pub io_fault: Option<String>,
    pub io_operation: Option<String>,
    pub io_token: Option<String>,
    #[serde(default)]
    pub io_after: u64,
    pub scoped_advance_hold: Option<String>,
    pub file_fixture: Option<String>,
}
fn path() -> Result<Option<PathBuf>> {
    let path = std::env::var_os("KILOGRAM_TEST_OD2_SCHEDULE");
    ensure!(
        cfg!(debug_assertions) || path.is_none(),
        "OD2 verification controls require debug assertions"
    );
    Ok(path.map(PathBuf::from))
}
pub(super) fn validate(root: &Path) -> Result<()> {
    if let Some(path) = path()? {
        ensure!(
            !path.canonicalize()?.starts_with(root.canonicalize()?),
            "verification controls inside state"
        );
        load()?;
    }
    Ok(())
}
pub(super) fn load() -> Result<Schedule2> {
    let _timing = timing::span(timing::Metric::HooksLoad);
    let Some(path) = path()? else {
        return Ok(Schedule2::default());
    };
    let raw = {
        let _timing = timing::span(timing::Metric::PublicRead);
        shared_admin::read_public(&path, 16 * 1024)?
    };
    let schedule: Schedule2 = serde_json::from_slice(&raw)?;
    ensure!(
        schedule.slot.is_none_or(|c| c < 2)
            && schedule.hold_lane.is_none_or(|c| c < 2)
            && schedule.hold_ordinals.len() <= 128
            && schedule.pause.as_ref().is_none_or(|s| s.len() <= 128)
            && schedule.io_token.as_ref().is_none_or(|s| s.len() <= 64)
            && schedule.io_fault.as_ref().is_none_or(|s| s.len() <= 32)
            && schedule.io_operation.as_ref().is_none_or(|s| s.len() <= 64)
            && schedule
                .operational_after_trial_number
                .is_none_or(|n| (1..=4).contains(&n))
            && schedule
                .lease_seconds
                .is_none_or(|n| (1..=300).contains(&n))
            && schedule.scoped_advance_hold.as_deref().is_none_or(|hold| {
                matches!(hold, "before-activation" | "before-locators" | "after-activation-reply")
            })
            && schedule.file_fixture.as_deref().is_none_or(|fixture| {
                matches!(fixture, "withhold-file-verification" | "hold-file-read"
                    | "fail-export-before-publish" | "hold-export-before-publish" | "hold-export-after-publish"
                    | "withhold-export-result" | "retain-export-temp")
            }),
        "verification control bounds"
    );
    Ok(schedule)
}
pub(super) fn file_fixture(name: &str, id: &Id, kind: &str) -> Result<bool> {
    let Some(path) = path()? else { return Ok(false) };
    if load()?.file_fixture.as_deref() != Some(name) {
        return Ok(false);
    }
    let hit = path.with_extension("file-hit");
    let value = serde_json::json!({"point":name,"id":hex(id),"kind":kind});
    std::fs::write(hit, serde_json::to_vec(&value)?)?;
    Ok(true)
}

pub(super) async fn hold_file_read(object: &Id, kind: &str) -> Result<()> {
    if file_fixture("hold-file-read", object, kind)? {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while load()?.file_fixture.as_deref() == Some("hold-file-read") {
            ensure!(tokio::time::Instant::now() < deadline, "Controlled file read barrier timed out");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    Ok(())
}

pub(super) fn hold_file_export(name: &str, id: &Id, cancelled: &impl Fn() -> bool) -> std::io::Result<()> {
    let barrier = || -> Result<()> {
        if file_fixture(name, id, "export")? {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !cancelled() && load()?.file_fixture.as_deref() == Some(name) {
                ensure!(Instant::now() < deadline, "Controlled export barrier timed out");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        Ok(())
    };
    barrier().map_err(std::io::Error::other)
}
impl Schedule2 {
    pub fn applies(&self, c: u8) -> bool {
        self.slot.is_none_or(|slot| slot == c)
    }
    pub fn held(&self, c: u8, lane: u8, n: u64) -> bool {
        self.applies(c) && self.hold_lane == Some(lane) && self.hold_ordinals.contains(&n)
    }
}
pub(super) fn clock() -> Result<Option<u64>> {
    let schedule = load()?;
    ensure!(
        !schedule.clock_failure,
        "ClockBlocked: injected fallible clock"
    );
    Ok(schedule.clock)
}
pub(super) fn after_native_trial(c: u8, number: u8) -> Result<()> {
    let schedule = load()?;
    if schedule.applies(c)
        && (schedule.operational_after_trial
            || schedule.operational_after_trial_number == Some(number))
    {
        return Err(kilogram_ratchet::ordered::NativeFailure::Operational(
            "verification failure after actual Native trial",
        )
        .into());
    }
    Ok(())
}
pub(super) fn checkpoint(name: &str, c: Option<u8>, public: serde_json::Value) -> Result<()> {
    let Some(path) = path()? else { return Ok(()) };
    let schedule = load()?;
    if schedule.pause.as_deref() != Some(name) || c.is_some_and(|c| !schedule.applies(c)) {
        return Ok(());
    }
    let hit = path.with_extension("hit");
    std::fs::write(
        &hit,
        serde_json::to_vec(
            &serde_json::json!({"pid":std::process::id(),"point":name,"slot":c,"public":public}),
        )?,
    )?;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&hit)?
        .sync_all()?;
    while {
        let s = load()?;
        s.pause.as_deref() == Some(name) && c.is_none_or(|c| s.applies(c))
    } {
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
pub(super) async fn transport_barrier(c: u8, kind: wire::FrameKind, ids: &[Id]) -> Result<()> {
    let Some(path) = path()? else { return Ok(()) };
    let blocked = |s: &Schedule2| {
        s.applies(c)
            && ((s.hold_window64 && ids.len() == 64)
                || (s.disable_ack && matches!(kind, wire::FrameKind::AckBatch) && !ids.is_empty()))
    };
    if !blocked(&load()?) {
        return Ok(());
    }
    let hit = path.with_extension("transport-hit");
    std::fs::write(
        &hit,
        serde_json::to_vec(
            &serde_json::json!({"pid":std::process::id(),"slot":c,"kind":kind as u8,"count":ids.len(),"ids":ids.iter().map(|id|hex(id)).collect::<Vec<_>>()}),
        )?,
    )?;
    std::fs::OpenOptions::new()
        .write(true)
        .open(hit)?
        .sync_all()?;
    while blocked(&load()?) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

#[cfg(all(test, feature = "verification-scoped-fixture"))]
pub(super) mod scoped_receipts {
    use super::*;
    use std::sync::{Arc, Mutex};

    static HOLD: Mutex<Option<(Id, Arc<Held>)>> = Mutex::new(None);

    #[derive(Default)]
    struct Held {
        receipts: Mutex<Vec<Id>>,
        released: tokio::sync::Notify,
    }

    pub(crate) struct Hold(Arc<Held>);

    impl Hold {
        pub(crate) fn new(epoch: Id) -> Self {
            let held = Arc::new(Held::default());
            let mut slot = HOLD.lock().expect("verification ACK hold lock");
            assert!(slot.is_none(), "one scoped receipt hold is supported");
            *slot = Some((epoch, held.clone()));
            Self(held)
        }

        pub(crate) fn contains(&self, receipt: Id) -> bool {
            self.0.receipts.lock().expect("verification receipt observation").contains(&receipt)
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            HOLD.lock().expect("verification ACK hold lock").take();
            self.0.released.notify_waiters();
        }
    }

    pub(in crate::ordered_dialog::runtime2) async fn before_write(frame: &wire::ParsedFrame2, ids: &[Id]) -> Result<()> {
        if ids.is_empty() || frame.body().kind() != wire::FrameKind::AckBatch {
            return Ok(());
        }
        let epoch = frame.body().value().fields(8)?[2].fixed::<32>()?;
        let held = {
            let slot = HOLD.lock().expect("verification ACK hold lock");
            slot.as_ref().filter(|(expected, _)| *expected == epoch).map(|(_, held)| held.clone())
        };
        if let Some(held) = held {
            let released = held.released.notified();
            {
                let slot = HOLD.lock().expect("verification ACK hold lock");
                if !slot.as_ref().is_some_and(|(_, active)| Arc::ptr_eq(active, &held)) {
                    return Ok(());
                }
                // Every retransmission of this bounded batch remains held.
                let mut receipts = held.receipts.lock().expect("verification receipt observation");
                *receipts = ids.to_vec();
            }
            released.await;
        }
        Ok(())
    }
}
pub(crate) async fn group_presenter_barrier(
    name: &'static str,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<bool> {
    let Some(path) = path()? else { return Ok(false) };
    if load()?.pause.as_deref() != Some(name) {
        return Ok(false);
    }
    let hit = path.with_extension("group-hit");
    let mut output = std::fs::File::create(hit)?;
    serde_json::to_writer(&mut output, &serde_json::json!({"pid":std::process::id(),"point":name}))?;
    output.sync_all()?;
    while !stop.load(std::sync::atomic::Ordering::Acquire)
        && load()?.pause.as_deref() == Some(name)
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(stop.load(std::sync::atomic::Ordering::Acquire))
}
pub(super) fn prefix_saved(c: u8, page: u64, public: serde_json::Value) -> Result<()> {
    let Some(path) = path()? else { return Ok(()) };
    let s = load()?;
    if !s.applies(c) || s.pause_prefix_page != Some(page) {
        return Ok(());
    }
    let hit = path.with_extension("prefix-hit");
    std::fs::write(
        &hit,
        serde_json::to_vec(
            &serde_json::json!({"pid":std::process::id(),"slot":c,"page":page,"public":public}),
        )?,
    )?;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&hit)?
        .sync_all()?;
    while {
        let s = load()?;
        s.applies(c) && s.pause_prefix_page == Some(page)
    } {
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
