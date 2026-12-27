//! No public DNS lookup or external relay in these tests.
use super::*;
use iroh_relay::server::{RelayConfig, Server, ServerConfig};
use tokio::time::timeout;

struct Client {
    tx: mpsc::Sender<Command>,
    rx: mpsc::Receiver<Event>,
    relayed: bool,
}

impl Client {
    async fn send(&self, command: Command) -> Result<()> {
        self.tx
            .send(command)
            .await
            .map_err(|_| anyhow::anyhow!("owner stopped"))
    }

    async fn next(&mut self, accept: impl Fn(&Event) -> bool) -> Result<Event> {
        loop {
            let evt = self.rx.recv().await.context("owner closed")?;
            match &evt {
                Event::Error { reason } => anyhow::bail!("owner error: {reason}"),
                Event::JoinFailed | Event::Expired => anyhow::bail!("pair failed"),
                Event::Path { kind, .. } => {
                    ensure!(*kind == "relay");
                    self.relayed = true;
                }
                _ => {}
            }
            if accept(&evt) {
                return Ok(evt);
            }
        }
    }

    async fn check(&mut self) -> Result<String> {
        let Event::Compare { code, .. } = self.next(|e| matches!(e, Event::Compare { .. })).await?
        else {
            unreachable!()
        };
        Ok(code)
    }
}

fn client(
    dir: &Path,
    network: Network,
    create: bool,
) -> (Client, impl Future<Output = Result<()>> + '_) {
    // Loopback only. Refuse even a test configuration error before opening sockets.
    assert!(network.relay_port.is_some());
    let (tx, cmds) = mpsc::channel(10);
    let (out, rx) = mpsc::channel(32);
    (
        Client {
            tx,
            rx,
            relayed: false,
        },
        run(dir, create, network, cmds, move |evt| {
            out.try_send(evt)
                .map_err(|_| anyhow::anyhow!("event overflow"))
        }),
    )
}

async fn via_relay(a: &mut Client, b: &mut Client, known: Option<String>) -> Result<String> {
    for c in [&mut *a, &mut *b] {
        c.next(|e| {
            matches!(
                e,
                Event::Opened {
                    mode: "internet",
                    ..
                }
            )
        })
        .await?;
    }
    let scope = if let Some(scope) = known {
        scope
    } else {
        a.send(Command::Invite).await?;
        let Event::Invitation { ticket, .. } =
            a.next(|e| matches!(e, Event::Invitation { .. })).await?
        else {
            unreachable!()
        };
        b.send(Command::Join { ticket }).await?;
        b.next(|e| matches!(e, Event::Joining { response: None }))
            .await?;
        let code = a.check().await?;
        ensure!(code == b.check().await?);
        a.send(Command::Confirm {
            code: code.clone(),
            name: "B".into(),
        })
        .await?;
        b.send(Command::Confirm {
            code,
            name: "A".into(),
        })
        .await?;
        let Event::Paired { scope, .. } = a.next(|e| matches!(e, Event::Paired { .. })).await?
        else {
            unreachable!()
        };
        b.next(|e| matches!(e,Event::Paired{scope:s,..} if s==&scope))
            .await?;
        scope
    };
    a.send(Command::Select {
        scope: scope.clone(),
    })
    .await?;
    let Event::Selected { view, .. } = a.next(|e| matches!(e, Event::Selected { .. })).await?
    else {
        unreachable!()
    };
    let request = encode(&[7; 16]);
    a.send(Command::Send {
        scope: scope.clone(),
        view,
        request: request.clone(),
        text: "проверка".into(),
    })
    .await?;
    let Event::Sent { event_id, .. } = a
        .next(|e| {
            matches!(
                e,
                Event::Sent {
                    number: 1,
                    delivered: false,
                    ..
                }
            )
        })
        .await?
    else {
        unreachable!()
    };
    b.next(|e|matches!(e,Event::Incoming{item,scope:s} if s==&scope && item.request==request && item.text=="проверка" && item.event_id==event_id)).await?;
    b.send(Command::Flush {
        scope: scope.clone(),
    })
    .await?;
    a.next(|e| matches!(e,Event::Delivered{last:1,scope:s,..} if s==&scope))
        .await?;
    if !a.relayed {
        a.next(|e| matches!(e, Event::Path { .. })).await?;
    }
    a.send(Command::Status {
        scope: scope.clone(),
        request,
    })
    .await?;
    a.next(|e| matches!(e,Event::Sent{event_id:id,delivered:true,..} if id==&event_id))
        .await?;
    if !b.relayed {
        b.next(|e| matches!(e, Event::Path { .. })).await?;
    }
    // Shutting down the other endpoint must clear the route without
    // publishing another message or probing the contact from Kilogram.
    b.send(Command::Stop).await?;
    a.next(|e| matches!(e,Event::Unavailable{scope:s} if s==&scope))
        .await?;
    a.send(Command::Stop).await?;
    Ok(scope)
}

#[test]
#[ignore = "integration"]
fn direct_relay_only_pair_post_reopen_reverse() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut config = ServerConfig::default();
            config.relay = Some(RelayConfig::new((Ipv4Addr::LOCALHOST, 0)));
            let relay = Server::spawn(config).await?;
            let addr = relay.http_addr().context("missing listener")?;
            ensure!(addr.ip() == Ipv4Addr::LOCALHOST);
            let mut network = Network::internet();
            network.relay_port = Some(addr.port());
            let area = tempfile::tempdir()?;
            let (left, right) = (area.path().join("a"), area.path().join("b"));
            let result = timeout(Duration::from_secs(30), async {
                let mut scope = None;
                for create in [true, false] {
                    let (mut a, owner_a) = client(&left, network, create);
                    let (mut b, owner_b) = client(&right, network, create);
                    let turn = if create {
                        via_relay(&mut a, &mut b, scope)
                    } else {
                        via_relay(&mut b, &mut a, scope)
                    };
                    let (_, _, id) = tokio::try_join!(owner_a, owner_b, turn)?;
                    scope = Some(id);
                }
                Ok::<_, anyhow::Error>(())
            })
            .await;
            relay.shutdown().await?;
            result.context("isolated relay timed out")?
        })
}
