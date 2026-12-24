//! Opt-in numerical diagnostics. No raw frames, credentials, payloads or keys.
use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

macro_rules! metrics {
    ($($name:ident),+ $(,)?) => {
        #[derive(Clone, Copy)]
        pub(super) enum Metric { $($name),+ }
        const NAMES: &[&str] = &[$(stringify!($name)),+];
    };
}
metrics!(
    MailboxSubmit,
    MailboxQueue,
    OwnerJob,
    OwnerIdle,
    LeaseCheck,
    Status,
    MaterializeTurn,
    MaterializeActive,
    DrainTurn,
    DrainActive,
    TrialSend,
    TrialReceive,
    QueueOperation,
    IngestOperation,
    AcknowledgeOperation,
    NativeEncrypt,
    NativeDecrypt,
    NativeFork,
    NativeSeal,
    NativeOpen,
    Snapshot,
    Current,
    Selected,
    Require,
    Seen,
    ParentRead,
    Credential,
    ClosedCommit,
    HooksLoad,
    PublicRead,
    LiveWindow,
    DebtPage,
    DeliveryItems,
    VerifyFrame,
    FrameSign,
    HeadBody,
    PrefixRequest,
    PrefixResponse,
    AckBody,
    AckItems,
    AckQuery,
    AckProgress,
    TakeDelivery,
    TakeAck,
    TakePrefix,
    Rpc,
    DataRound,
    PushLive,
    ServerSession,
    ReadRound,
);

#[derive(Default)]
struct Counter {
    count: AtomicU64,
    nanos: AtomicU64,
    max_nanos: AtomicU64,
}
static ENABLED: OnceLock<bool> = OnceLock::new();
static COUNTERS: OnceLock<Vec<Counter>> = OnceLock::new();
// Small numeric lifecycle evidence for the same explicit debug-only opt-in.
// No keys, message bodies, raw errors, addresses or authentication tokens.
#[derive(Clone, Copy)]
#[repr(u64)]
pub(super) enum Event {
    OwnLocator = 1,
    PeerLocator = 2,
    InvalidateContext = 3,
    InvalidateAll = 4,
    Admitted = 5,
    SelectedPath = 6,
    OutboundEnded = 7,
    AdmissionCancelled = 8,
    DialStage = 9,
    AdmissionFailed = 10,
    InboundStage = 11,
    IncomingAddressValidated = 12,
    LinkBranchError = 13,
}
const EVENT_CAP: usize = 512;
struct Events {
    started: Instant,
    rows: Vec<[u64; 4]>,
    dropped: u64,
}
impl Events {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            rows: Vec::new(),
            dropped: 0,
        }
    }
    fn push(&mut self, kind: Event, slot: u8, value: u64) {
        if self.rows.len() == EVENT_CAP {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        self.rows.push([
            u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX),
            kind as u64,
            u64::from(slot),
            value,
        ]);
    }
}
static EVENTS: OnceLock<Mutex<Events>> = OnceLock::new();
pub(super) fn event(kind: Event, slot: u8, value: u64) {
    if enabled()
        && let Ok(mut events) = EVENTS.get_or_init(|| Mutex::new(Events::new())).lock()
    {
        events.push(kind, slot, value);
    }
}
/// Diagnostic-only branch, typed error family, and validity at observation.
/// No request, address, error string, or application bytes are retained.
pub(super) fn link_branch_error(link: &super::admission::Link2, branch: u64, error: &anyhow::Error) {
    if !enabled() {
        return;
    }
    let family = if error.downcast_ref::<tokio::time::error::Elapsed>().is_some() {
        1
    } else if error.downcast_ref::<iroh::endpoint::ConnectionError>().is_some() {
        2
    } else if error.downcast_ref::<iroh::endpoint::ReadError>().is_some() {
        3
    } else if error.downcast_ref::<iroh::endpoint::ReadExactError>().is_some() {
        4
    } else if error.downcast_ref::<std::io::Error>().is_some() {
        5
    } else {
        0
    };
    let invalid = !link.valid.load(std::sync::atomic::Ordering::Acquire);
    let expired = Instant::now() >= link.deadline;
    event(Event::LinkBranchError, link.c,
        (branch << 8) | (family << 2) | (u64::from(invalid) << 1) | u64::from(expired));
}

fn enabled() -> bool {
    cfg!(debug_assertions)
        && *ENABLED
            .get_or_init(|| std::env::var("KILOGRAM_TEST_OD2_TIMINGS").is_ok_and(|s| s == "1"))
}
#[cfg(all(test, feature = "verification-scoped-fixture"))]
pub(super) fn phase(name: &'static str, c: u8) {
    static START: OnceLock<Instant> = OnceLock::new();
    if enabled() {
        let us = START.get_or_init(Instant::now).elapsed().as_micros();
        eprintln!("od2_phase us={us} c={c} name={name}");
    }
}

pub(super) fn instant() -> Option<Instant> {
    enabled().then(Instant::now)
}
pub(super) fn record(metric: Metric, start: Option<Instant>) {
    if let Some(start) = start {
        let counters = COUNTERS.get_or_init(|| NAMES.iter().map(|_| Counter::default()).collect());
        let value = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let counter = &counters[metric as usize];
        counter.count.fetch_add(1, Ordering::Relaxed);
        counter.nanos.fetch_add(value, Ordering::Relaxed);
        counter.max_nanos.fetch_max(value, Ordering::Relaxed);
    }
}
pub(super) struct Span {
    metric: Metric,
    start: Option<Instant>,
}
pub(super) fn span(metric: Metric) -> Span {
    Span {
        metric,
        start: instant(),
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        record(self.metric, self.start);
    }
}
/// Runtime guard emits one bounded summary after graceful shutdown/error unwind.
pub(super) struct Report;
impl Drop for Report {
    fn drop(&mut self) {
        if !enabled() {
            return;
        }
        if let Some(counters) = COUNTERS.get() {
            let mut summary = String::new();
            for (name, counter) in NAMES.iter().zip(counters) {
                let count = counter.count.load(Ordering::Relaxed);
                if count > 0 {
                    use std::fmt::Write;
                    let _ = writeln!(
                        &mut summary,
                        "metric={name} count={count} nanos={} max_nanos={}",
                        counter.nanos.load(Ordering::Relaxed),
                        counter.max_nanos.load(Ordering::Relaxed)
                    );
                    eprintln!(
                        "od2_diag pid={} metric={name} count={count} nanos={} max_nanos={}",
                        std::process::id(),
                        counter.nanos.load(Ordering::Relaxed),
                        counter.max_nanos.load(Ordering::Relaxed)
                    );
                }
            }
            // Explicit numerical-only test evidence, since the ordinary owner
            // correctly discards private runtime stdout/stderr. Never overwrite.
            if let Some(directory) = std::env::var_os("KILOGRAM_TEST_OD2_TIMING_DIRECTORY") {
                use std::io::Write;
                let path = std::path::PathBuf::from(directory)
                    .join(format!("runtime-{}.timings", std::process::id()));
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                {
                    let _ = file.write_all(summary.as_bytes());
                }
            }
        }
        if let Some(directory) = std::env::var_os("KILOGRAM_TEST_OD2_TIMING_DIRECTORY")
            && let Some(events) = EVENTS.get()
            && let Ok(events) = events.lock()
        {
            use std::io::Write;
            let path = std::path::PathBuf::from(directory)
                .join(format!("runtime-{}.events", std::process::id()));
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                let _ = writeln!(file, "v=1 cap={EVENT_CAP} dropped={}", events.dropped);
                for [micros, kind, slot, value] in &events.rows {
                    let _ = writeln!(file, "us={micros} event={kind} slot={slot} value={value}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn usable_peer_locator_scope_trace_is_bounded_numeric_only() {
        let mut events = Events::new();
        for n in 0..EVENT_CAP + 17 {
            events.push(Event::Admitted, 1, n as u64);
        }
        assert_eq!(events.rows.len(), EVENT_CAP);
        assert_eq!(events.dropped, 17);
        assert!(events.rows.windows(2).all(|p| p[0][0] <= p[1][0]));
        assert_eq!(events.rows[EVENT_CAP - 1][3], (EVENT_CAP - 1) as u64);
    }
}
