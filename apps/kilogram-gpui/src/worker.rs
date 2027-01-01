//! One dedicated thread owns the profile, SQLCipher connection and network.
//! The desktop and owner communicate through bounded in-process channels.
use kilogram_core_v2::direct::{self, Command, Event, Network};
use serde_json::{Value, json};
use std::{path::PathBuf, thread};

#[derive(Clone)]
pub struct Commands(tokio::sync::mpsc::Sender<Command>);

impl Commands {
    // Only called by decoder threads, never from the GPUI event loop.
    pub fn block(&self, scope: &str, token: &str, outgoing: bool, part: u32) -> Option<Vec<u8>> {
        let (answer, rx) = std::sync::mpsc::channel();
        self.0
            .try_send(Command::MediaBlock {
                scope: scope.into(),
                token: token.into(),
                outgoing,
                part,
                answer,
            })
            .ok()?;
        rx.recv_timeout(std::time::Duration::from_secs(8)).ok()
    }
    pub fn try_send(&self, value: Value) -> Result<(), ()> {
        self.0
            .try_send(serde_json::from_value(value).map_err(|_| ())?)
            .map_err(|_| ())
    }
}

#[derive(Clone, Copy)]
pub enum Start {
    Resume,
    Create,
}
pub struct Port {
    pub send: Commands,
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
    let (send, commands) = tokio::sync::mpsc::channel(24);
    let (events, receiver) = async_channel::bounded(12);
    thread::Builder::new()
        .name("kilogram-session".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let journal = journal::Journal::start(mode);
            let drive = || -> anyhow::Result<bool> {
                let create = matches!(mode, Start::Create);
                if create && let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let network = if local_test() {
                    Network::local()
                } else if create {
                    Network::internet()
                } else {
                    Network::resume(&path)?
                };
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                let mut stopped = false;
                let emit = |event: Event| -> anyhow::Result<()> {
                    let msg = serde_json::to_value(event)?;
                    if let Some(log) = &journal {
                        log.sink.observe(&msg);
                    }
                    if msg["event"] == "stopped" {
                        stopped = true;
                    } else {
                        events
                            .send_blocking(msg)
                            .map_err(|_| anyhow::anyhow!("window closed"))?;
                    }
                    Ok(())
                };
                let run = || runtime.block_on(direct::run(&path, create, network, commands, emit));
                if let Some(log) = &journal {
                    let sink = log.sink.clone();
                    direct::with_diagnostics(move |line| sink.trace(line), run)?;
                } else {
                    run()?;
                }
                Ok(stopped)
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(drive));
            let in_use = matches!(&result, Ok(Err(err)) if err.is::<direct::ProfileInUse>());
            let success = matches!(result, Ok(Ok(true)));
            if !success {
                let _ = events.send_blocking(json!({"event":"disconnected"}));
            }
            if let Some(log) = journal {
                log.finish(success, None);
            }
            let _ = events
                .send_blocking(json!({"event":"exit","success":success,"profile_in_use":in_use}));
        })?;
    Ok(Port {
        send: Commands(send),
        events: receiver,
    })
}
