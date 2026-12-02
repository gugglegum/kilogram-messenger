//! Controlled membership/send boundaries around a REAL exclusive UDP socket.
//! These tests run Discovery::start_with_io and the production lifecycle loop.
//! They do not claim to reproduce an OS membership leak or historical timeout.
use super::*;

#[derive(Default)]
struct State {
    failures: Vec<(Boundary, usize, io::ErrorKind)>,
    attempts: Vec<Boundary>,
    events: Vec<String>,
    registered: usize,
    started: usize,
    active: usize,
    peak_active: usize,
    opens: usize,
    closes: usize,
    memberships: Vec<Ipv4Addr>,
    peak_memberships: usize,
    sends: usize,
    changed: bool,
    change_after_send: bool,
}
pub(super) struct Probe {
    address: SocketAddrV4,
    state: Mutex<State>,
}
impl Probe {
    fn new(failures: Vec<(Boundary, usize, io::ErrorKind)>) -> Result<Arc<Self>> {
        let reservation = std::net::UdpSocket::bind("127.0.0.1:0")?;
        let SocketAddr::V4(address) = reservation.local_addr()? else {
            bail!("IPv4 fixture")
        };
        drop(reservation);
        Ok(Arc::new(Self {
            address,
            state: Mutex::new(State {
                failures,
                ..State::default()
            }),
        }))
    }
    pub(super) fn attempt(&self, boundary: Boundary) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        assert!(state.attempts.len() < 256, "Bounded test attempts");
        state.attempts.push(boundary);
        if let Some((_, remaining, kind)) = state
            .failures
            .iter_mut()
            .find(|(b, n, _)| *b == boundary && *n > 0)
        {
            *remaining -= 1;
            let kind = *kind;
            state.events.push(format!("failure:{boundary:?}"));
            return Err(io::Error::from(kind));
        }
        if boundary == Boundary::Bind {
            assert_eq!(state.active, 0, "Replacement before old socket closure");
        }
        Ok(())
    }
    pub(super) fn bind_address(&self) -> SocketAddrV4 {
        self.address
    }
    pub(super) fn opened(&self) {
        let mut state = self.state.lock().unwrap();
        state.active += 1;
        state.opens += 1;
        state.peak_active = state.peak_active.max(state.active);
        state.events.push("native-open".into());
    }
    pub(super) fn closed(&self) {
        // Called only AFTER production OwnedSocket has dropped its real socket.
        let mut state = self.state.lock().unwrap();
        assert_eq!(state.active, 1);
        state.active -= 1;
        state.closes += 1;
        state.memberships.clear();
        state.events.push("native-closed".into());
    }
    pub(super) fn addresses(&self) -> Vec<SocketAddr> {
        let state = self.state.lock().unwrap();
        let cohort = if state.changed { 202 } else { 201 };
        (1..=8)
            .map(|i| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(10, cohort, 0, i), 4242)))
            .collect()
    }
    pub(super) fn joined(&self, ip: Ipv4Addr) {
        let mut state = self.state.lock().unwrap();
        assert_eq!(state.active, 1);
        assert!(!state.memberships.contains(&ip));
        state.memberships.push(ip);
        state.peak_memberships = state.peak_memberships.max(state.memberships.len());
        assert!(
            state.memberships.len() <= ADDRESSES,
            "Actual accounting exceeds cap"
        );
    }
    pub(super) fn left(&self, ip: Ipv4Addr) {
        let mut state = self.state.lock().unwrap();
        assert!(state.memberships.contains(&ip));
        state.memberships.retain(|a| *a != ip);
    }
    pub(super) fn sent(&self) {
        let mut state = self.state.lock().unwrap();
        state.sends += 1;
        if state.change_after_send {
            state.changed = true;
        }
    }
    pub(super) fn registered(&self) {
        self.state.lock().unwrap().registered += 1;
    }
    pub(super) fn started(&self) {
        self.state.lock().unwrap().started += 1;
    }
    async fn wait(&self, check: impl Fn(&State) -> bool) -> Result<()> {
        timeout(Duration::from_secs(18), async {
            loop {
                if check(&self.state.lock().unwrap()) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .context("Production lifecycle observation timeout")
    }
    fn closure(&self, case: &str) -> Result<()> {
        let state = self.state.lock().unwrap();
        ensure!(state.active == 0 && state.opens == state.closes && state.peak_active <= 1);
        ensure!(state.registered == 1 && state.started == 1 && state.peak_memberships <= 8);
        // An exclusive same-port bind after close proves native handle closure,
        // independently of the observer's membership/accounting counters.
        let rebound = std::net::UdpSocket::bind(self.address)?;
        drop(rebound);
        println!(
            "LOCAL_DISCOVERY_LIFECYCLE_PASS {}",
            json!({"case":case,"provider_registrations":state.registered,"tasks":state.started,"opens":state.opens,"closes":state.closes,"peak_sockets":state.peak_active,"peak_controlled_memberships":state.peak_memberships,"attempts":state.attempts.len(),"sends":state.sends,"events":state.events,"native_exclusive_rebind":true})
        );
        Ok(())
    }
}
async fn start(probe: Arc<Probe>) -> Result<(Endpoint, Discovery, decision::Ingress)> {
    let endpoint = Endpoint::builder(iroh::endpoint::presets::Minimal)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")?
        .bind()
        .await?;
    let (ui, ingress) = Ui::channel(true);
    let discovery = Discovery::start_with_io(
        endpoint.clone(),
        Some(SecretKey::from_bytes(&[43; 32]).public()),
        ui,
        Arc::new(tokio::sync::Notify::new()),
        SocketIo { probe: Some(probe) },
    )?;
    Ok((endpoint, discovery, ingress))
}

#[tokio::test]
async fn local_discovery_lifecycle_initial_bind_recovers_same_provider() -> Result<()> {
    let probe = Probe::new(vec![(Boundary::Bind, 1, io::ErrorKind::AddrNotAvailable)])?;
    let (endpoint, discovery, _ingress) = start(probe.clone()).await?;
    let shared = discovery.shared.clone();
    let endpoint_id = endpoint.id();
    probe.wait(|s| s.sends > 0).await?;
    ensure!(Arc::ptr_eq(&shared, &discovery.shared) && endpoint.id() == endpoint_id);
    ensure!(
        *shared.expected.lock().unwrap()
            == std::collections::BTreeSet::from([SecretKey::from_bytes(&[43; 32]).public()])
    );
    discovery.close().await?;
    endpoint.close().await;
    probe.closure("initial-bind-recovery")
}

#[tokio::test]
async fn local_discovery_lifecycle_interface_and_send_recover_without_overlap() -> Result<()> {
    let probe = Probe::new(vec![
        (Boundary::Interface, 1, io::ErrorKind::AddrNotAvailable),
        (Boundary::Send, 1, io::ErrorKind::NetworkUnreachable),
    ])?;
    let (endpoint, discovery, _ingress) = start(probe.clone()).await?;
    probe.wait(|s| s.sends > 0).await?;
    ensure!(probe.state.lock().unwrap().opens == 3);
    discovery.close().await?;
    endpoint.close().await;
    probe.closure("interface-and-send-recovery")
}

#[tokio::test]
async fn local_discovery_lifecycle_failed_leave_closes_before_changed_cohort() -> Result<()> {
    let probe = Probe::new(vec![(Boundary::Leave, 1, io::ErrorKind::AddrNotAvailable)])?;
    probe.state.lock().unwrap().change_after_send = true;
    let (endpoint, discovery, _ingress) = start(probe.clone()).await?;
    probe
        .wait(|s| {
            s.opens == 2
                && s.memberships.len() == 8
                && s.memberships.iter().all(|ip| ip.octets()[1] == 202)
        })
        .await?;
    {
        let state = probe.state.lock().unwrap();
        ensure!(
            state.events
                == [
                    "native-open",
                    "failure:Leave",
                    "native-closed",
                    "native-open"
                ]
        );
        ensure!(state.peak_memberships == 8 && state.closes == 1);
    }
    discovery.close().await?;
    endpoint.close().await;
    probe.closure("failed-leave-before-new-cohort")
}

#[tokio::test]
async fn local_discovery_lifecycle_cancel_recovery_is_prompt_and_no_retry() -> Result<()> {
    let probe = Probe::new(vec![(Boundary::Bind, 100, io::ErrorKind::AddrNotAvailable)])?;
    let (endpoint, discovery, _ingress) = start(probe.clone()).await?;
    probe.wait(|s| s.attempts.len() == 1).await?;
    let before = Instant::now();
    discovery.close().await?;
    ensure!(
        before.elapsed() < Duration::from_secs(1),
        "Recovery ignored cancellation"
    );
    endpoint.close().await;
    ensure!(probe.state.lock().unwrap().attempts.len() == 1);
    probe.closure("cancel-during-recovery")
}

#[tokio::test]
async fn local_discovery_lifecycle_unknown_failure_stays_failed() -> Result<()> {
    let probe = Probe::new(vec![(Boundary::Bind, 1, io::ErrorKind::PermissionDenied)])?;
    let (endpoint, mut discovery, _ingress) = start(probe.clone()).await?;
    // Observe the actual fatal task outcome before close; do not cancel it first.
    let task = discovery.task.as_mut().context("Lifecycle task")?;
    timeout(Duration::from_secs(2), async {
        while !task.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("Fatal lifecycle did not finish")?;
    let result = discovery.close().await;
    endpoint.close().await;
    let error = result.expect_err("Unknown failure was converted to clean exit");
    ensure!(
        error
            .downcast_ref::<SocketFailure>()
            .is_some_and(|e| e.source.kind() == io::ErrorKind::PermissionDenied)
    );
    ensure!(probe.state.lock().unwrap().attempts.len() == 1);
    ensure!(unavailable(&anyhow::anyhow!("A non-socket failure")).is_none());
    probe.closure("unknown-failure-remains-failed")
}

#[tokio::test]
async fn local_discovery_lifecycle_owned_socket_guard_is_non_panicking() -> Result<()> {
    let mut owned = OwnedSocket {
        socket: Some(UdpSocket::bind("127.0.0.1:0").await?),
        probe: None,
    };
    let address = owned.udp()?.local_addr()?;
    drop(owned.socket.take());
    let error = owned
        .udp()
        .err()
        .context("Missing socket guard accepted None")?;
    ensure!(error.kind() == io::ErrorKind::Other && error.to_string() == "Owned live socket");
    ensure!(unavailable(&anyhow::Error::new(error)).is_none());
    let mut raw = [0; 1];
    let io = SocketIo::default();
    ensure!(io.receive(&owned, &mut raw).await.is_err());
    ensure!(io.join(&owned, Ipv4Addr::LOCALHOST).is_err());
    ensure!(io.leave(&owned, Ipv4Addr::LOCALHOST).is_err());
    ensure!(io.interface(&owned, Ipv4Addr::LOCALHOST).is_err());
    ensure!(io.send(&owned, &raw).await.is_err());
    drop(owned);
    drop(std::net::UdpSocket::bind(address)?);
    println!(
        "LOCAL_DISCOVERY_GUARD_PASS {}",
        json!({"live_socket_access":true,"missing_socket_returns_error":true,"unknown_failure_retried":false,"all_five_IO_boundaries_refuse":true,"native_same_port_rebind":true})
    );
    Ok(())
}
