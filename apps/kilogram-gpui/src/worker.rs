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

mod journal;

pub fn local_test() -> bool {
    cfg!(feature = "lab")
        && std::env::args_os()
            .nth(1)
            .is_some_and(|flag| flag == "--local-profile")
}

pub fn profile() -> Option<PathBuf> {
    let mut args = std::env::args_os().skip(1);
    let path = match args.next() {
        None => std::env::current_exe().ok()?.with_file_name("Data"),
        #[cfg(feature = "lab")]
        Some(flag) if flag == "--profile" || flag == "--local-profile" => {
            PathBuf::from(args.next()?)
        }
        #[cfg(feature = "lab")]
        Some(flag) if flag == "--trace-profile" => {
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
            let journal = journal::Journal::start(mode);
            let mut exit_code = None;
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
                // Lab-only packet tracing is separate from the portable journal.
                cmd.env_remove("KILOGRAM_TRACE_HANDOVER")
                    .env_remove("KILOGRAM_TRACE_MAPPING")
                    .env_remove("KILOGRAM_FIELD_LOG");
                if journal.is_some() {
                    cmd.env("KILOGRAM_FIELD_LOG", "1").stderr(Stdio::piped());
                } else {
                    cmd.stderr(Stdio::null());
                }
                let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
                let recorder = journal.as_ref().and_then(|log| {
                    let sink = log.sink.clone();
                    let input = child.stderr.take()?;
                    thread::Builder::new()
                        .name("kilogram-diagnostics".into())
                        .spawn(move || sink.pipe(input))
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
                        if let Some(log) = &journal {
                            log.sink.observe(&msg);
                        }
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
                let status = child.wait()?;
                exit_code = status.code();
                if let Some(recorder) = recorder {
                    let _ = recorder.join();
                }
                Ok(status.success() && stopped)
            };
            let success = drive().unwrap_or(false);
            if let Some(log) = journal {
                log.finish(success, exit_code);
            }
            let _ = events.send_blocking(json!({"event":"exit","success":success}));
        })?;
    Ok(Port {
        send,
        events: receiver,
    })
}
