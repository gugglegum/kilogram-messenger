//! Local control by bounded JSON lines. No test controller or peer key input.
#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use kilogram_core_v2::direct::{Command, Event, Network, run};
    use std::{
        io::{self, BufRead, Read, Write},
        path::PathBuf,
    };
    let mut args = std::env::args_os().skip(1);
    let mode = args.next().context("expected create or open")?;
    #[cfg(feature = "direct-diagnostics")]
    if mode == "lan6-check" {
        let role = args.next().context("missing role")?;
        ensure!(
            args.next().is_none() && (role == "listen" || role == "dial"),
            "bad role"
        );
        return kilogram_core_v2::direct::diagnostics::lan6(role == "dial");
    }
    #[cfg(feature = "direct-diagnostics")]
    if mode == "idle-check" {
        ensure!(args.next().is_none(), "unexpected arguments");
        return kilogram_core_v2::direct::diagnostics::idle_check();
    }
    #[cfg(feature = "direct-diagnostics")]
    if mode == "qad-check" || mode == "nat-check" || mode == "refresh-check" {
        ensure!(args.next().is_none(), "unexpected arguments");
        return kilogram_core_v2::direct::diagnostics::qad_check(
            mode == "nat-check",
            mode == "refresh-check",
        );
    }
    #[cfg(feature = "direct-diagnostics")]
    if mode == "link-check" || mode == "direction-check" {
        let role = args.next().context("expected listen or dial")?;
        let role = role.to_str().context("bad role")?;
        if mode == "direction-check" {
            ensure!(args.next().is_none(), "direction check pins its relay");
            return kilogram_core_v2::direct::diagnostics::direction_check(role);
        }
        let relay = args
            .next()
            .map(|arg| arg.into_string().map_err(|_| anyhow::anyhow!("bad relay")))
            .transpose()?;
        ensure!(args.next().is_none(), "unexpected arguments");
        return kilogram_core_v2::direct::diagnostics::run(role, relay.as_deref());
    }
    let path = PathBuf::from(args.next().context("expected a profile directory")?);
    if mode == "check-copy" && args.next().is_none() {
        return Network::check_copy(&path);
    }
    let network = match args.next() {
        None if mode == "resume" => Network::resume(&path)?,
        None => Network::local(),
        Some(flag) if mode != "resume" && flag == "--nearby" => Network::nearby()?,
        Some(flag) if mode != "resume" && flag == "--internet" => Network::internet(),
        Some(flag) if mode != "resume" && flag == "--lan" => {
            let mut address = || -> anyhow::Result<_> {
                Ok(args
                    .next()
                    .context("missing IP")?
                    .to_str()
                    .context("invalid IP")?
                    .parse()?)
            };
            Network::lan(address()?, address()?)?
        }
        _ => anyhow::bail!("expected --nearby, --internet or --lan LOCAL_IPV4 PEER_IPV4"),
    };
    ensure!(
        (mode == "create" || mode == "open" || mode == "resume") && args.next().is_none(),
        "usage: kilogram-direct-v2 create|open|resume DIRECTORY [--nearby|--internet|--lan LOCAL_IPV4 PEER_IPV4]"
    );
    let (tx, rx) = tokio::sync::mpsc::channel::<Command>(16);
    std::thread::Builder::new()
        .name("control".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            let mut line = Vec::new();
            loop {
                line.clear();
                let Ok(size) = input.by_ref().take(262145).read_until(b'\n', &mut line) else {
                    break;
                };
                if size == 0 || size > 262144 {
                    break;
                }
                let command = serde_json::from_slice(&line).unwrap_or(Command::Invalid);
                if tx.blocking_send(command).is_err() {
                    break;
                }
            }
        })?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run(&path, mode == "create", network, rx, |event: Event| {
        let mut stdout = io::stdout().lock();
        serde_json::to_writer(&mut stdout, &event)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
        Ok(())
    }))
}

#[cfg(not(windows))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("this profile requires Windows DPAPI")
}
