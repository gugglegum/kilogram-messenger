//! One window, one provider/task, at most one owned multicast socket.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boundary {
    Bind,
    Join,
    Leave,
    Interface,
    Send,
    Receive,
}
impl Boundary {
    fn name(self) -> &'static str {
        match self {
            Self::Bind => "bind",
            Self::Join => "join",
            Self::Leave => "leave",
            Self::Interface => "interface",
            Self::Send => "send",
            Self::Receive => "receive",
        }
    }
}
#[derive(Debug)]
struct SocketFailure {
    boundary: Boundary,
    source: io::Error,
}
impl std::fmt::Display for SocketFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Local discovery {}: {}",
            self.boundary.name(),
            self.source
        )
    }
}
impl std::error::Error for SocketFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}
fn at<T>(boundary: Boundary, result: io::Result<T>) -> Result<T> {
    result.map_err(|source| SocketFailure { boundary, source }.into())
}
fn unavailable(error: &anyhow::Error) -> Option<&SocketFailure> {
    let failure = error.downcast_ref::<SocketFailure>()?;
    use io::ErrorKind::*;
    matches!(
        failure.source.kind(),
        AddrInUse
            | AddrNotAvailable
            | NetworkDown
            | NetworkUnreachable
            | HostUnreachable
            | NotConnected
            | ConnectionAborted
            | ConnectionReset
            | Interrupted
            | WouldBlock
            | TimedOut
    )
    .then_some(failure)
}

// Test hooks exist only at these socket/interface I/O boundaries. The production
// loop and membership accounting below are used unchanged by the native tests.
#[derive(Default)]
struct SocketIo {
    #[cfg(test)]
    probe: Option<Arc<tests::Probe>>,
}
struct OwnedSocket {
    socket: Option<UdpSocket>,
    #[cfg(test)]
    probe: Option<Arc<tests::Probe>>,
}
impl OwnedSocket {
    fn udp(&self) -> io::Result<&UdpSocket> {
        self.socket
            .as_ref()
            .ok_or_else(|| io::Error::other("Owned live socket"))
    }
}
impl Drop for OwnedSocket {
    fn drop(&mut self) {
        // Close the actual native handle FIRST. No clone is ever made.
        drop(self.socket.take());
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            probe.closed();
        }
    }
}
impl SocketIo {
    fn attempt(&self, boundary: Boundary) -> io::Result<()> {
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            return probe.attempt(boundary);
        }
        let _ = boundary;
        Ok(())
    }
    fn bind(&self) -> Result<OwnedSocket> {
        at(Boundary::Bind, self.attempt(Boundary::Bind))?;
        let address = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT);
        #[cfg(test)]
        let address = self.probe.as_ref().map_or(address, |p| p.bind_address());
        let socket = at(
            Boundary::Bind,
            socket2::Socket::new(
                socket2::Domain::IPV4,
                socket2::Type::DGRAM,
                Some(socket2::Protocol::UDP),
            ),
        )?;
        let reuse = true;
        #[cfg(test)]
        let reuse = reuse && self.probe.is_none();
        at(Boundary::Bind, socket.set_reuse_address(reuse))?;
        at(Boundary::Bind, socket.set_recv_buffer_size(64 * 1024))?;
        at(Boundary::Bind, socket.bind(&SocketAddr::V4(address).into()))?;
        at(Boundary::Bind, socket.set_nonblocking(true))?;
        at(Boundary::Bind, socket.set_multicast_loop_v4(true))?;
        at(Boundary::Bind, socket.set_multicast_ttl_v4(255))?;
        let socket = at(Boundary::Bind, UdpSocket::from_std(socket.into()))?;
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            probe.opened();
        }
        Ok(OwnedSocket {
            socket: Some(socket),
            #[cfg(test)]
            probe: self.probe.clone(),
        })
    }
    fn addresses(&self, endpoint: &Endpoint) -> Vec<SocketAddr> {
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            return probe.addresses();
        }
        own_addresses(endpoint)
    }
    fn join(&self, socket: &OwnedSocket, ip: Ipv4Addr) -> Result<()> {
        at(Boundary::Join, self.attempt(Boundary::Join))?;
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            probe.joined(ip);
            return Ok(());
        }
        at(Boundary::Join, socket.udp()?.join_multicast_v4(GROUP, ip))
    }
    fn leave(&self, socket: &OwnedSocket, ip: Ipv4Addr) -> Result<()> {
        at(Boundary::Leave, self.attempt(Boundary::Leave))?;
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            probe.left(ip);
            return Ok(());
        }
        at(Boundary::Leave, socket.udp()?.leave_multicast_v4(GROUP, ip))
    }
    fn interface(&self, socket: &OwnedSocket, ip: Ipv4Addr) -> Result<()> {
        at(Boundary::Interface, self.attempt(Boundary::Interface))?;
        #[cfg(test)]
        if self.probe.is_some() {
            return Ok(());
        }
        at(
            Boundary::Interface,
            socket2::SockRef::from(socket.udp()?).set_multicast_if_v4(&ip),
        )
    }
    async fn send(&self, socket: &OwnedSocket, raw: &[u8]) -> Result<()> {
        at(Boundary::Send, self.attempt(Boundary::Send))?;
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            probe.sent();
            return Ok(());
        }
        at(
            Boundary::Send,
            socket.udp()?.send_to(raw, (GROUP, PORT)).await,
        )?;
        Ok(())
    }
    async fn receive(
        &self,
        socket: &OwnedSocket,
        raw: &mut [u8],
    ) -> io::Result<(usize, SocketAddr)> {
        #[cfg(test)]
        if self.probe.is_some() {
            return std::future::pending().await;
        }
        socket.udp()?.recv_from(raw).await
    }
    fn registered(&self) {
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            probe.registered();
        }
    }
    fn started(&self) {
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            probe.started();
        }
    }
}
pub(in crate::peer_chat) struct Discovery {
    pub(in crate::peer_chat) shared: Arc<Shared>,
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<Result<()>>>,
}
impl Drop for Discovery {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}
impl Discovery {
    pub(in crate::peer_chat) fn start(
        endpoint: Endpoint,
        expected: Option<EndpointId>,
        ui: Ui,
        wake: Arc<tokio::sync::Notify>,
    ) -> Result<Self> {
        Self::start_with_io(endpoint, expected, ui, wake, SocketIo::default())
    }
    fn start_with_io(
        endpoint: Endpoint,
        expected: Option<EndpointId>,
        ui: Ui,
        wake: Arc<tokio::sync::Notify>,
        io: SocketIo,
    ) -> Result<Self> {
        let shared = Arc::new(Shared {
            wake: Some(wake),
            ..Shared::new(expected)
        });
        Self::start_shared(endpoint, shared, ui, io)
    }
    pub(in crate::peer_chat) fn start_many(
        endpoint: Endpoint,
        saved: Vec<(EndpointId, Option<Arc<tokio::sync::Notify>>)>,
        ui: Ui,
    ) -> Result<Self> {
        let shared = Arc::new(Shared::new(None));
        shared.expect_many(saved)?;
        Self::start_shared(endpoint, shared, ui, SocketIo::default())
    }
    fn start_shared(endpoint: Endpoint, shared: Arc<Shared>, ui: Ui, io: SocketIo) -> Result<Self> {
        endpoint
            .address_lookup()
            .context("Iroh address lookup services unavailable")?
            .add(shared.clone());
        io.registered();
        let (stop, rx) = watch::channel(false);
        let inner = shared.clone();
        let task = tokio::spawn(async move {
            let result = run(endpoint, inner.clone(), rx, ui.clone(), io).await;
            invalidate(&inner);
            if let Err(error) = &result {
                ui.emit(
                    "local_discovery_status",
                    "Локальный поиск остановлен с ошибкой. Продолжаю обычные попытки связи.",
                    json!({"socket_ready":false,"primary_error":format!("{error:#}")}),
                );
            }
            result
        });
        Ok(Self {
            shared,
            stop,
            task: Some(task),
        })
    }
    pub(in crate::peer_chat) async fn close(mut self) -> Result<()> {
        self.stop.send_replace(true);
        if let Some(mut task) = self.task.take() {
            timeout(Duration::from_secs(2), &mut task)
                .await
                .context("Local discovery shutdown unconfirmed")???;
        }
        Ok(())
    }
}
fn invalidate(shared: &Shared) {
    shared.invalidate();
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Ready(bool),
    Recovery(Boundary, io::ErrorKind),
}
fn status(ui: &Ui, last: &mut Option<Status>, next: Status, error: Option<&anyhow::Error>) {
    if *last == Some(next) {
        return;
    }
    *last = Some(next);
    let (active, recovery, text) = match next {
        Status::Ready(true) => (
            true,
            false,
            "Локальный поиск запущен. Обнаруженный адрес всё равно проходит проверку прежнего собеседника.",
        ),
        Status::Ready(false) => (
            false,
            false,
            "Локальный поиск пока не запущен; продолжаю обычные попытки связи.",
        ),
        Status::Recovery(..) => (
            false,
            true,
            "Локальный поиск временно недоступен; повторяю автоматически. Обычные попытки связи продолжаются; /quit — выход.",
        ),
    };
    ui.emit("local_discovery_status",text,json!({"socket_ready":active,"recovery":recovery,"retry_seconds":if recovery{Some(CADENCE.as_secs())}else{None},"primary_error":error.map(|e|format!("{e:#}")),"scope":"IPv4-multicast","metadata":"opaque-endpoint-and-addresses-only"}));
}
async fn run(
    endpoint: Endpoint,
    shared: Arc<Shared>,
    mut stop: watch::Receiver<bool>,
    ui: Ui,
    io: SocketIo,
) -> Result<()> {
    io.started();
    let mut last = None;
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        let result = match io.bind() {
            Ok(socket) => {
                let result =
                    run_socket(&endpoint, &socket, &shared, &mut stop, &ui, &io, &mut last).await;
                // This conclusively closes ALL memberships, including a failed
                // leave with unknown residual membership. Replacement is later.
                drop(socket);
                result
            }
            Err(error) => Err(error),
        };
        invalidate(&shared);
        match result {
            Ok(()) => return Ok(()),
            Err(error) => {
                let Some(failure) = unavailable(&error) else {
                    return Err(error);
                };
                status(
                    &ui,
                    &mut last,
                    Status::Recovery(failure.boundary, failure.source.kind()),
                    Some(&error),
                );
                if *stop.borrow() {
                    return Ok(());
                }
                tokio::select! {_=stop.changed()=>return Ok(()),_=tokio::time::sleep(CADENCE)=>{}}
            }
        }
    }
}
async fn run_socket(
    endpoint: &Endpoint,
    socket: &OwnedSocket,
    shared: &Shared,
    stop: &mut watch::Receiver<bool>,
    ui: &Ui,
    io: &SocketIo,
    last: &mut Option<Status>,
) -> Result<()> {
    let mut tick = tokio::time::interval(CADENCE);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut joined = Vec::<Ipv4Addr>::new();
    let mut own = Vec::new();
    let mut raw = [0u8; PACKET + 1];
    let mut window = Instant::now();
    let mut used = 0usize;
    let mut last_reply = Instant::now()
        .checked_sub(Duration::from_secs(2))
        .context("Local clock")?;
    let mut shown = Vec::new();
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        if window.elapsed() >= Duration::from_secs(1) {
            window = Instant::now();
            used = 0;
        }
        if used == 8 {
            tokio::select! {_=stop.changed()=>return Ok(()),_=tokio::time::sleep(Duration::from_secs(1).saturating_sub(window.elapsed()))=>{}}
            continue;
        }
        let send = tokio::select! {
            _=stop.changed()=>return Ok(()),
            _=tick.tick()=>{
                shared.expire(Instant::now());own=io.addresses(endpoint);
                ensure!(own.len()<=ADDRESSES,"Local interface/address cap");
                let mut wanted:Vec<_>=own.iter().filter_map(|a|if let SocketAddr::V4(a)=a{Some(*a.ip())}else{None}).collect();wanted.sort_unstable();wanted.dedup();
                let removed:Vec<_>=joined.iter().copied().filter(|ip|!wanted.contains(ip)).collect();
                for ip in removed {io.leave(socket,ip)?;joined.retain(|old|*old!=ip);}
                for ip in wanted {if !joined.contains(&ip){ensure!(joined.len()<ADDRESSES,"Local membership cap");io.join(socket,ip)?;joined.push(ip);}}
                if joined.is_empty(){status(ui,last,Status::Ready(false),None);}true
            }
            received=io.receive(socket,&mut raw)=>{
                used+=1;
                let(n,source)=match received {Ok(v)=>v,Err(e) if e.raw_os_error()==Some(10040)=>continue,Err(e)=>return at(Boundary::Receive,Err(e))};
                if n>PACKET {continue}let SocketAddr::V4(source)=source else{continue};let now=Instant::now();
                let prior=shared.observed_addresses();let query=shared.receive(&raw[..n],*source.ip(),now)==Some(true);
                let current=shared.observed_addresses();
                if prior!=current && current!=shown{if std::env::var_os("KILOGRAM_TEST_PEER_NO_EXTERNAL_LOOKUP").is_some(){ui.emit("local_discovery_candidate","Получен недоверенный локальный адрес прежнего endpoint.",json!({"source":SOURCE,"addresses":current}));}shown=current;}
                query && now.saturating_duration_since(last_reply)>=Duration::from_secs(1)
            }
        };
        if send && !own.is_empty() {
            let query = query()?;
            for ip in &joined {
                let announce = announcement_on_interface(endpoint.id(), &own, *ip)?;
                io.interface(socket, *ip)?;
                io.send(socket, &announce).await?;
                if last_reply.elapsed() >= CADENCE {
                    io.send(socket, &query).await?;
                }
            }
            last_reply = Instant::now();
            status(ui, last, Status::Ready(true), None);
        }
    }
}
#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;
