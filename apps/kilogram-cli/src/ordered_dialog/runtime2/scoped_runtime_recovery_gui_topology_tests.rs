//! Qualification bootstrap only. Readiness contains DHT sockets and nothing
//! from Kilogram account profiles or Iroh endpoints.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    path::{Path, PathBuf},
    time::Duration,
};

// Match the existing background GUI Job's whole bound. The stop marker
// normally closes both bootstrap sockets as soon as the GUI case exits.
const GUI_JOB_LIMIT: Duration = Duration::from_secs(1560);

fn addr(socket: &UdpSocket) -> Result<SocketAddrV4> {
    match socket.local_addr()? {
        SocketAddr::V4(address) if address.ip().is_loopback() => Ok(address),
        _ => anyhow::bail!("GUI DHT fixture requires IPv4 loopback"),
    }
}

async fn serve(directory: &Path) -> Result<()> {
    let directory = directory.canonicalize()?;
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/usable-peer-chat").canonicalize()?;
    ensure!(directory.is_dir() && directory.starts_with(workspace)
        && directory.file_name().and_then(|part| part.to_str()).is_some_and(|part| part.starts_with("recovery-gui-dht-")),
        "Expected a disposable DHT directory inside the project");
    let ready = directory.join("dht-ready.json");
    let partial = directory.join("dht-ready.json.partial");
    let stop = directory.join("dht-stop");
    ensure!(!ready.try_exists()? && !stop.try_exists()? && !partial.try_exists()?, "DHT fixture directory was already used");
    let reservations = (0..8)
        .map(|_| UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)))
        .collect::<Result<Vec<_>, _>>()?;
    let addresses: Vec<_> = reservations.iter().map(addr).collect::<Result<_>>()?;
    drop(reservations);
    let seeds = [
        mainline::Dht::builder()
            .isolated_loopback(addresses[0], &addresses[1..2], &addresses)
            .server_mode()
            .build()?,
        mainline::Dht::builder()
            .isolated_loopback(addresses[1], &addresses[..1], &addresses)
            .server_mode()
            .build()?,
    ];
    let mut output = OpenOptions::new().create_new(true).write(true).open(&partial)?;
    serde_json::to_writer(&mut output, &serde_json::json!({
        "bootstrap": addresses[..2],
        "destinations": addresses,
    }))?;
    output.flush()?;
    drop(output);
    fs::rename(partial, ready)?;
    println!("RECOVERY_GUI_DHT_READY isolated_destinations=8 bootstrap=2");
    let completed = tokio::time::timeout(GUI_JOB_LIMIT, async {
        while !stop.try_exists()? {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<(), anyhow::Error>(())
    }).await;
    drop(seeds);
    tokio::time::timeout(Duration::from_secs(10), async {
        for endpoint in &addresses[..2] {
            while UdpSocket::bind(endpoint).is_err() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }).await.context("GUI DHT bootstrap sockets did not close")?;
    completed.context("GUI DHT stop did not arrive")??;
    println!("RECOVERY_GUI_DHT_CLEAN released_bootstrap=2");
    Ok(())
}

#[tokio::test]
async fn scoped_gui_recovery_dht_servers() -> Result<()> {
    let Some(directory) = std::env::var_os("KILOGRAM_RECOVERY_GUI_DHT_EVIDENCE") else {
        println!("RECOVERY_GUI_DHT_SKIPPED fixture_directory_absent");
        return Ok(());
    };
    serve(&PathBuf::from(directory)).await
}
