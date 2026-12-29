//! One child, one pair of private anonymous pipes. No shell, TCP control port,
//! polling, message log or key material in the desktop process.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc::{SyncSender, sync_channel},
    thread,
};

#[derive(Clone, Copy)]
pub enum Start {
    Resume,
    Create,
}
pub struct Port {
    pub send: SyncSender<Value>,
    pub events: async_channel::Receiver<Value>,
}

pub fn local_test() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|flag| flag == "--local-profile")
}

// Field checks on a previously created test profile only. The normal
// launcher never saves stderr. Keep only the worker's fixed phase markers.
fn trace_profile() -> bool {
    cfg!(debug_assertions)
        && std::env::args_os()
            .nth(1)
            .is_some_and(|s| s == "--trace-profile")
}

fn record_phases(input: impl Read, mut file: std::fs::File) {
    let lines = BufReader::new(input.take(256 * 1024)).lines();
    for line in lines.map_while(Result::ok) {
        let mut words = line.split_ascii_whitespace();
        if let (Some("handover"), Some(t), Some(tag), None) =
            (words.next(), words.next(), words.next(), words.next())
            && let Ok(ms) = t.parse::<u64>()
            && tag.len() <= 48
            && (matches!(tag, "selected_ipv4" | "selected_ipv6")
                || (tag.starts_with("wire_") || tag.starts_with("quic_"))
                    && tag
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                || tag.bytes().all(|c| c.is_ascii_lowercase() || c == b'_'))
            && writeln!(file, "{ms} {tag}").is_err()
        {
            break;
        }
    }
}

pub fn profile() -> Option<PathBuf> {
    let mut args = std::env::args_os().skip(1);
    let path = match args.next() {
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("Kilogram")
            .join("Direct-v2"),
        Some(flag) if flag == "--profile" || flag == "--local-profile" => {
            PathBuf::from(args.next()?)
        }
        Some(_) if trace_profile() => {
            let path = PathBuf::from(args.next()?);
            path.is_dir().then_some(path)?
        }
        _ => return None,
    };
    (path.is_absolute() && args.next().is_none()).then_some(path)
}

pub fn launch(path: PathBuf, mode: Start) -> std::io::Result<Port> {
    let (send, commands) = sync_channel::<Value>(24);
    let (events, receiver) = async_channel::bounded(12);
    thread::Builder::new()
        .name("kilogram-session".into())
        .spawn(move || {
            let drive = || -> std::io::Result<bool> {
                let exe = std::env::current_exe()?.with_file_name("kilogram-direct-v2.exe");
                let mut cmd = Command::new(exe);
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x0800_0000);
                }
                match mode {
                    Start::Resume => {
                        // Even an accidentally reused Internet profile must not start
                        // networking from a local-only launcher.
                        cmd.arg(if local_test() { "open" } else { "resume" })
                            .arg(&path);
                    }
                    Start::Create => {
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        cmd.arg("create").arg(&path);
                        if !local_test() {
                            cmd.arg("--internet");
                        }
                    }
                }
                let trace = if trace_profile() && matches!(mode, Start::Resume) {
                    let name = format!("handover-{}.log", std::process::id());
                    let file = std::fs::File::create_new(path.join(name))?;
                    cmd.env("KILOGRAM_TRACE_HANDOVER", "1")
                        .stderr(Stdio::piped());
                    Some(file)
                } else {
                    cmd.stderr(Stdio::null());
                    None
                };
                let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
                let recorder = trace.and_then(|file| {
                    let input = child.stderr.take()?;
                    thread::Builder::new()
                        .name("kilogram-test-phases".into())
                        .spawn(move || record_phases(input, file))
                        .ok()
                });
                let mut input = child.stdin.take().unwrap();
                let mut output = BufReader::new(child.stdout.take().unwrap());
                let writer = thread::Builder::new()
                    .name("kilogram-commands".into())
                    .spawn(move || {
                        while let Ok(msg) = commands.recv() {
                            let Ok(mut line) = serde_json::to_vec(&msg) else {
                                break;
                            };
                            line.push(b'\n');
                            if line.len() > 262144
                                || input.write_all(&line).is_err()
                                || msg["op"] == "finish"
                            {
                                break;
                            }
                        }
                    });
                let mut stopped = false;
                if writer.is_ok() {
                    let mut line = Vec::new();
                    loop {
                        line.clear();
                        if !matches!(
                            output
                                .by_ref()
                                .take(34_000_000)
                                .read_until(b'\n', &mut line),
                            Ok(1..)
                        ) || line.last() != Some(&b'\n')
                        {
                            break;
                        }
                        let Ok(msg) = serde_json::from_slice::<Value>(&line) else {
                            break;
                        };
                        if msg["event"] == "stopped" {
                            stopped = true;
                            break;
                        }
                        if events.send_blocking(msg).is_err() {
                            break;
                        }
                    }
                }
                drop(output);
                if !stopped {
                    let _ = events.send_blocking(json!({"event":"disconnected"}));
                }
                let success = child.wait()?.success();
                if let Some(recorder) = recorder {
                    let _ = recorder.join();
                }
                Ok(success && stopped)
            };
            let success = drive().unwrap_or(false);
            let _ = events.send_blocking(json!({"event":"exit","success":success}));
        })?;
    Ok(Port {
        send,
        events: receiver,
    })
}
