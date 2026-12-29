//! Friends build, local only. Do not copy stderr, UI objects or free-form
//! errors. A malformed trace is discarded before crossing the writer channel.
use super::Start;
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    thread,
    time::Instant,
};

const MAX_LOG: u64 = 2 * 1024 * 1024;
const MAX_RECORD: u64 = 384;
const PHASES: &[&str] = &[
    "bind_retry",
    "chat_idle_release",
    "close_begin",
    "close_drain_expired",
    "close_endpoint_begin",
    "close_endpoint_done",
    "close_local_begin",
    "close_mapping_begin",
    "close_profile_done",
    "close_receipt_timeout",
    "discard_previous_path",
    "end_cids",
    "end_idle",
    "end_local",
    "end_peer",
    "end_remote_transport",
    "end_reset",
    "end_timeout",
    "end_transport",
    "end_version",
    "fresh_bound",
    "fresh_client_won",
    "fresh_confirmed",
    "fresh_control_incomplete",
    "fresh_control_stream",
    "fresh_deadline",
    "fresh_dial",
    "fresh_failed",
    "fresh_fallback",
    "fresh_first_tx",
    "fresh_handshake",
    "fresh_in_failed",
    "fresh_in_proof",
    "fresh_in_quic",
    "fresh_initial",
    "fresh_initial_held",
    "fresh_initial_other_ip",
    "fresh_initial_other_port",
    "fresh_no_rx",
    "fresh_no_tx",
    "fresh_offer",
    "fresh_order_deadline",
    "fresh_order_default",
    "fresh_order_failed",
    "fresh_order_reused",
    "fresh_order_reversed",
    "fresh_out_failed",
    "fresh_out_proof",
    "fresh_out_quic",
    "fresh_peer_declined",
    "fresh_peer_retired",
    "fresh_preserved",
    "fresh_punch",
    "fresh_rx",
    "fresh_rx_before_dial",
    "fresh_server_won",
    "fresh_start_received",
    "fresh_start_sent",
    "fresh_stun_agree",
    "fresh_stun_both",
    "fresh_stun_both_missing",
    "fresh_stun_invalid",
    "fresh_stun_ip",
    "fresh_stun_missing",
    "fresh_stun_overlap",
    "fresh_stun_port",
    "fresh_stun_retry_a",
    "fresh_stun_retry_b",
    "fresh_translated",
    "fresh_tx",
    "fresh_tx_before_dial",
    "fresh_wait_offer",
    "fresh_wait_start",
    "greeting_fallback",
    "greeting_fallback_failed",
    "greeting_fallback_reply",
    "greeting_parallel",
    "greeting_relay_ready",
    "greeting_stalled",
    "greeting_yielded",
    "hello_accepted",
    "idle_release",
    "incoming_connected",
    "incoming_handshake_deadline",
    "incoming_handshake_error",
    "last_path_lost",
    "mapping_new_port",
    "mapping_same_port",
    "mapping_stopped",
    "network_available",
    "network_down",
    "network_gateway",
    "network_moved",
    "network_profile",
    "network_replaced",
    "no_report",
    "peer_stalled",
    "probe_parked",
    "probe_retry",
    "probe_reverse",
    "probe_reverse_reply",
    "recent_direct_hint",
    "reciprocal_connected",
    "reciprocal_expired",
    "reciprocal_failed",
    "reciprocal_no_round",
    "reciprocal_start",
    "relay_ready",
    "return_available",
    "route_connecting",
    "route_direct",
    "route_relay",
    "route_unavailable",
    "route_unknown",
    "standby_dial",
    "standby_failed",
    "standby_return",
    "join_parallel",
    "join_alternative",
    "relay_redial",
    "push_primary_lost",
    "push_parallel",
    "reciprocal_overlap",
    "standby_selected",
    "start_offline",
    "start_online",
    "transport_binding",
    "transport_bound",
    "transport_closed",
    "transport_closing",
    "trial_cancelled",
    "trial_ended",
    "trial_link_closed",
    "trial_parent_closed",
    "trial_serve_ended",
    "trial_socket_closed",
];

fn parse(bytes: &[u8]) -> Option<Value> {
    let mut parts = std::str::from_utf8(bytes).ok()?.split_ascii_whitespace();
    if parts.next()? != "kgd" {
        return None;
    }
    let elapsed = parts.next()?.parse::<u64>().ok()?;
    let peer = parts.next()?.parse::<u64>().ok()?;
    let trial = parts.next()?.parse::<u64>().ok()?;
    let event = parts.next()?;
    let names = match event {
        "trial" => "server crossed hint",
        "ipv4_public" | "ipv4_local" | "ipv6_global" | "ipv6_local" | "via_relay" | "no_path" => {
            "server region rtt_ms lost tx rx"
        }
        "quic" => {
            "addr_tx addr_rx reach_tx reach_rx challenge_tx challenge_rx answer_tx answer_rx lost"
        }
        "network" => {
            "udp4 udp6 varies4 varies6 observed4 observed6 stun4 listed4 stun_listed preferred"
        }
        "home" => "region connected error",
        "qad" => "started4 ok4 timeout4 resolve4 quic4 empty4 found4 lost4 no_route6",
        "stun" => "checks replies agreed overlap ip port both rechecks recovered",
        "relay" => "up fail down limited changes",
        "relay_health" => "ping_timeouts",
        "punch" => {
            "attempts started targets direct_skip deferred no_local lookup_error no_addresses refused"
        }
        "join_start" | "hello_start" => "handover reused recent",
        "push_leg" => "backup opened path region closed answered",
        "exchange_timeout" | "exchange_error" | "exchange_refused" | "exchange_yielded"
        | "exchange_reply" => "op stage duration_ms",
        other if PHASES.contains(&other) => "",
        _ => return None,
    };
    let mut row = json!({"event":event, "core_ms":elapsed});
    if peer != 0 {
        row["peer"] = json!(format!("{peer:016x}"));
    }
    if trial != 0 {
        row["trial"] = json!(trial);
    }
    for key in names.split_ascii_whitespace() {
        row[key] = json!(parts.next()?.parse::<u64>().ok()?);
    }
    parts.next().is_none().then_some(row)
}

fn project(msg: &Value) -> Option<Value> {
    let msg = if msg["event"] == "result" {
        &msg["response"]
    } else {
        msg
    };
    match msg["event"].as_str()? {
        "port_mapping" => {
            let state = match msg["state"].as_str()? {
                s @ ("active" | "pending" | "off" | "busy" | "disabled" | "stale"
                | "network_changed" | "different_gateway" | "different_wan" | "expired"
                | "nested_nat" | "no_gateway" | "no_observation" | "no_socket" | "no_wan"
                | "wan_changed" | "rebound" | "bind" | "discovery" | "random" | "receive"
                | "refused" | "send" | "timeout" | "unsupported" | "unusable"
                | "long_lease") => s,
                _ => "other",
            };
            Some(json!({"event":"port_mapping","state":state}))
        }
        "error" => {
            let class = match msg["reason"].as_str() {
                Some("already known") => "duplicate",
                Some("expired invitation") => "expired",
                Some("address not permitted") => "address",
                Some("wrong invitation" | "invalid return code") => "invalid",
                Some("no suitable local network") => "network",
                Some("busy") => "busy",
                _ => "other",
            };
            Some(json!({"event":"command_error", "class":class}))
        }
        s @ ("file_ready"
        | "file_cached"
        | "file_paused"
        | "file_saved"
        | "file_failed"
        | "opened"
        | "invitation"
        | "joining"
        | "join_failed"
        | "compare"
        | "cancelled"
        | "expired"
        | "confirmed"
        | "paired"
        | "closing_connections"
        | "stopped") => Some(json!({"event":s})),
        _ => None,
    }
}

// Legacy diagnostic stream fixtures exercise strict record boundaries.
use std::io::{BufRead, BufReader, Read};
#[cfg(test)]
fn drain(input: impl Read, mut send: impl FnMut(Value)) {
    let mut reader = BufReader::new(input);
    let mut line = Vec::new();
    let mut overflow = false;
    loop {
        line.clear();
        let Ok(1..) = reader
            .by_ref()
            .take(MAX_RECORD)
            .read_until(b'\n', &mut line)
        else {
            break;
        };
        if !line.ends_with(b"\n") {
            overflow = true;
            continue;
        }
        if !overflow && let Some(row) = parse(&line) {
            send(row);
        }
        overflow = false;
    }
}

#[derive(Clone)]
pub(super) struct Sink {
    tx: SyncSender<Value>,
    dropped: Arc<AtomicU64>,
    start: Instant,
}
impl Sink {
    fn send(&self, mut row: Value) {
        row["ms"] = json!(self.start.elapsed().as_millis());
        if self.tx.try_send(row).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn observe(&self, msg: &Value) {
        if let Some(row) = project(msg) {
            self.send(row);
        }
    }

    pub(super) fn trace(&self, line: &str) {
        if line.len() < MAX_RECORD as usize
            && let Some(row) = parse(line.as_bytes())
        {
            self.send(row);
        }
    }
}

pub(super) struct Journal {
    pub sink: Sink,
    writer: thread::JoinHandle<()>,
}

impl Journal {
    pub(super) fn start(mode: Start) -> Option<Self> {
        let path = std::env::current_exe().ok()?.with_file_name("Logs");
        let mut entropy = [0; 8];
        getrandom::fill(&mut entropy).ok()?;
        let run = format!("{:016x}", u64::from_le_bytes(entropy));
        let build = option_env!("KILOGRAM_BUILD_ID")
            .filter(|s| {
                s.len() <= 48
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
            })
            .unwrap_or("friends-04");
        let header = json!({
            "event":"session","run":run,"app":"Kilogram","format":1,"utc":jiff::Timestamp::now().as_second(),
            "version":env!("CARGO_PKG_VERSION"),"build":build,
            "os":std::env::consts::OS,"arch":std::env::consts::ARCH,
            "lab":cfg!(feature="lab"),"create":matches!(mode,Start::Create)
        });
        let (tx, rx) = sync_channel::<Value>(256);
        let dropped = Arc::new(AtomicU64::new(0));
        let sink = Sink {
            tx,
            dropped: dropped.clone(),
            start: Instant::now(),
        };
        let writer = thread::Builder::new()
            .name("kilogram-log".into())
            .spawn(move || {
                let Ok(mut log) = Log::open(&path, &header) else {
                    return;
                };
                let mut sequence = 0u64;
                while let Ok(mut row) = rx.recv() {
                    // One short flush delay per burst. Sleep indefinitely when idle.
                    loop {
                        let lost = dropped.swap(0, Ordering::Relaxed);
                        if lost != 0 {
                            row["dropped"] = json!(lost);
                        }
                        row["run"] = json!(run);
                        sequence += 1;
                        row["seq"] = json!(sequence);
                        if log.write(&row).is_err() {
                            return;
                        }
                        match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                            Ok(next) => row = next,
                            Err(_) => break,
                        }
                    }
                    if let Some(out) = log.file.as_mut()
                        && out.flush().is_err()
                    {
                        return;
                    }
                }
            })
            .ok()?;
        Some(Self { sink, writer })
    }

    pub(super) fn finish(self, success: bool, code: Option<i32>) {
        self.sink
            .send(json!({"event":"exit","success":success,"code":code}));
        drop(self.sink);
        let _ = self.writer.join();
    }
}

struct Log {
    _lock: File,
    dir: PathBuf,
    file: Option<BufWriter<File>>,
    len: u64,
    header: Vec<u8>,
}

fn ordinary(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(io::Error::other("not an ordinary file")),
    }
}

// Do not append unrecognized data to a file users will share, or rotate over
// an unrelated pre-existing file of the same name.
fn journal_file(path: &Path) -> io::Result<()> {
    ordinary(path)?;
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut first = Vec::new();
    let len = BufReader::new(file.take(1024)).read_until(b'\n', &mut first)?;
    if len == 0
        || serde_json::from_slice::<Value>(&first)
            .is_ok_and(|v| v["event"] == "session" && v["format"] == 1 && v["app"] == "Kilogram")
    {
        return Ok(());
    }
    Err(io::Error::other("unrecognized journal"))
}

impl Log {
    fn open(dir: &Path, header: &Value) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        if !fs::symlink_metadata(dir)?.is_dir() {
            return Err(io::Error::other("not a directory"));
        }
        let lock = dir.join(".journal.lock");
        ordinary(&lock)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock)?;
        lock.try_lock().map_err(io::Error::other)?;
        let name = dir.join("Kilogram.log");
        journal_file(&name)?;
        let file = OpenOptions::new().append(true).create(true).open(name)?;
        let len = file.metadata()?.len();
        let mut header = serde_json::to_vec(header)?;
        header.push(b'\n');
        let mut log = Self {
            _lock: lock,
            dir: dir.to_owned(),
            file: Some(BufWriter::new(file)),
            len,
            header,
        };
        log.append(&[], true)?;
        Ok(log)
    }

    fn write(&mut self, row: &Value) -> io::Result<()> {
        let mut data = serde_json::to_vec(row)?;
        data.push(b'\n');
        self.append(&data, false)
    }

    fn append(&mut self, data: &[u8], start: bool) -> io::Result<()> {
        let rotate = self.len
            + data.len() as u64
            + if start {
                self.header.len() as u64 + 1
            } else {
                0
            }
            > MAX_LOG;
        if rotate {
            if let Some(mut out) = self.file.take() {
                out.flush()?;
            }
            let name = self.dir.join("Kilogram.log");
            let previous = self.dir.join("Kilogram.previous.log");
            journal_file(&previous)?;
            fs::rename(&name, previous)?;
            self.file = Some(BufWriter::new(File::create_new(name)?));
            self.len = 0;
        }
        let out = self
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("log closed"))?;
        if start || rotate {
            if self.len > 0 {
                // A crash may have left a truncated final JSON record.
                out.write_all(b"\n")?;
                self.len += 1;
            }
            out.write_all(&self.header)?;
            self.len += self.header.len() as u64;
        }
        out.write_all(data)?;
        self.len += data.len() as u64;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_only_known_markers_and_exact_counters() {
        let secret = "private text and C:\\secret.msg";
        assert!(project(&json!({"event":"incoming", "item":secret})).is_none());
        assert!(
            project(&json!({"event":"profile","name":secret,"avatar":secret,"about":secret}))
                .is_none()
        );
        assert_eq!(
            project(&json!({"event":"file_ready","scope":secret,"name":secret,"data":secret})),
            Some(json!({"event":"file_ready"}))
        );
        assert_eq!(
            project(&json!({"event":"result","response":{"event":"invitation","ticket":secret}})),
            Some(json!({"event":"invitation"}))
        );
        assert_eq!(
            project(&json!({"event":"error", "reason":secret})),
            Some(json!({"event":"command_error", "class":"other"}))
        );
        assert_eq!(
            project(&json!({"event":"compare","code":secret,"peer":secret})),
            Some(json!({"event":"compare"}))
        );
        let mut bytes = vec![b'x'; MAX_RECORD as usize];
        assert_eq!(
            parse(b"kgd 2 3 0 relay_health 5").unwrap()["ping_timeouts"],
            5
        );
        assert_eq!(
            parse(b"kgd 2 3 0 push_leg 1 1 2 4 0 1").unwrap()["region"],
            4
        );
        assert!(parse(b"kgd 2 3 0 push_leg 1 1 2 4 0 1 private").is_none());
        for event in [
            "hello_accepted",
            "return_available",
            "standby_return",
            "push_primary_lost",
            "push_parallel",
            "reciprocal_overlap",
            "fresh_wait_offer",
            "fresh_control_stream",
            "fresh_control_incomplete",
        ] {
            let line = format!("kgd 2 3 4 {event}");
            assert_eq!(parse(line.as_bytes()).unwrap()["event"], event);
            assert!(parse(format!("{line} {secret}").as_bytes()).is_none());
        }
        bytes.extend_from_slice(b"kgd 2 3 4 fresh_confirmed\nkgd 3 3 4 private\nkgd 4 3 4 trial 1 1\nkgd 5 3 4 trial 1 1 0 42\nkgd 6 3 4 fresh_bound 192.0.2.1\nkgd 7 3 4 fresh_stun_agree\nkgd 8 3 4 fresh_failed");
        let mut rows = vec![];
        drain(&bytes[..], |v| rows.push(v));
        assert_eq!(
            rows,
            [json!({"core_ms":7,"peer":"0000000000000003","trial":4,"event":"fresh_stun_agree"})]
        );
    }

    #[test]
    fn rotates_with_header_and_refuses_unrelated_files() -> io::Result<()> {
        let mut random = [0; 8];
        getrandom::fill(&mut random).map_err(|_| io::Error::other("no randomness"))?;
        let dir =
            std::env::temp_dir().join(format!("kilogram-log-{:016x}", u64::from_le_bytes(random)));
        fs::create_dir(&dir)?;
        let header = json!({"app":"Kilogram","event":"session","format":1});
        let active = dir.join("Kilogram.log");
        let previous = dir.join("Kilogram.previous.log");
        {
            let mut log = Log::open(&dir, &header)?;
            assert!(Log::open(&dir, &header).is_err());
            log.len = MAX_LOG;
            log.write(&json!({"event":"route_direct"}))?;
        }
        for path in [&active, &previous] {
            journal_file(path)?;
            assert!(fs::metadata(path)?.len() <= MAX_LOG);
        }
        assert!(fs::read_to_string(&active)?.contains("route_direct"));
        fs::write(&active, "keep")?;
        assert!(Log::open(&dir, &header).is_err());
        assert_eq!(fs::read_to_string(&active)?, "keep");
        fs::remove_file(active)?;
        fs::remove_file(previous)?;
        fs::remove_file(dir.join(".journal.lock"))?;
        fs::remove_dir(dir)
    }
}
