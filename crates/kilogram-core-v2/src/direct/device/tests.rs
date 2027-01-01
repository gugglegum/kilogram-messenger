use super::*;
use std::{fs, process};

// Keep both endpoints offline. In particular, a port collision must never
// be the reason the clone fails to start.
#[test]
#[ignore = "integration"]
fn direct_copied_profile_exclusion() -> Result<()> {
    const CHILD: &str = "KILOGRAM_COPY_LEASE_CHILD";
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let net = Network::internet();
    if let Some(directory) = std::env::var_os(CHILD) {
        let _watchdog = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(30));
            process::exit(72);
        });
        let root = Path::new(&directory);
        for path in [root.join("original"), root.join("copy")] {
            let result = rt.block_on(open(&path, false, net, false));
            ensure!(matches!(result, Err(ref err) if err.is::<ProfileInUse>()));
            ensure!(matches!(Network::check_copy(&path), Err(err) if err.is::<ProfileInUse>()));
        }
        // A second identity in the same Windows account must still work.
        // Exit without unwinding or releasing the lease explicitly.
        let (_other, sockets) = rt.block_on(open(&root.join("other"), true, net, false))?;
        ensure!(sockets.endpoint().is_none());
        process::exit(73);
    }

    let area = tempfile::tempdir()?;
    let original = area.path().join("original");
    let copy = area.path().join("copy");
    let (mut owner, sockets) = rt.block_on(open(&original, true, net, false))?;
    let id = owner.local.device;
    rt.block_on(owner.shutdown(None, true))?;
    rt.block_on(sockets.close())?;
    drop(owner);
    fs::create_dir(&copy)?;
    for file in ["device.dpapi", "key.dpapi", "history.db", "writer.lock"] {
        fs::copy(original.join(file), copy.join(file))?;
    }
    let before = fs::read(copy.join("history.db"))?;
    let (mut owner, sockets) = rt.block_on(open(&original, false, net, false))?;
    ensure!(matches!(
        rt.block_on(open(&copy, false, net, false)),
        Err(err) if err.is::<ProfileInUse>()
    ));
    let status = process::Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "direct::device::tests::direct_copied_profile_exclusion",
            "--test-threads=1",
        ])
        .env(CHILD, area.path())
        .status()?;
    ensure!(
        status.code() == Some(73),
        "lease child exited with {status}"
    );
    ensure!(fs::read(copy.join("history.db"))? == before);
    ensure!(!copy.join("history.db-wal").exists());
    Network::check_copy(&area.path().join("other"))?;
    rt.block_on(owner.shutdown(None, true))?;
    rt.block_on(sockets.close())?;
    drop(owner);
    Network::check_copy(&copy)?;
    let (mut fresh, sockets) = rt.block_on(open(&copy, false, net, false))?;
    ensure!(fresh.local.device == id);
    ensure!(matches!(Network::check_copy(&original), Err(err) if err.is::<ProfileInUse>()));
    rt.block_on(fresh.shutdown(None, true))?;
    rt.block_on(sockets.close())?;
    drop(fresh);
    Network::check_copy(&original)
}
