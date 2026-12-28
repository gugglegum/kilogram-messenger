//! A single prearranged exchange on the same unique-local /64. Pipe the
//! ephemeral public identity and address only to the other test computer.
use super::*;
use std::net::Ipv6Addr;

const ALPN: &[u8] = b"kilogram/test/ipv6-lan/1";

fn local() -> Result<Ipv6Addr> {
    let mut list = Vec::new();
    for nic in ipconfig::get_adapters()? {
        if nic.oper_status() == ipconfig::OperStatus::IfOperStatusUp
            && matches!(
                nic.if_type(),
                ipconfig::IfType::EthernetCsmacd | ipconfig::IfType::Ieee80211
            )
            && !nic.gateways().is_empty()
        {
            list.extend(nic.ip_addresses().iter().filter_map(|a| match a {
                std::net::IpAddr::V6(v6) if v6.is_unique_local() => Some(*v6),
                _ => None,
            }));
        }
    }
    let ip = *list.first().context("missing local IPv6 prefix")?;
    ensure!(
        list.iter().all(|v| same_net(*v, ip)),
        "ambiguous local IPv6 prefix"
    );
    Ok(ip)
}
fn same_net(a: Ipv6Addr, b: Ipv6Addr) -> bool {
    a.is_unique_local() && a.octets()[..8] == b.octets()[..8]
}

async fn echo(link: &Connection, send_first: bool) -> Result<()> {
    for seq in 1u8..=2 {
        if (seq == 1) == send_first {
            let (mut tx, mut rx) = link.open_bi().await?;
            tx.write_all(&[seq]).await?;
            tx.finish()?;
            ensure!(rx.read_to_end(1).await? == [seq + 2]);
        } else {
            let (mut tx, mut rx) = link.accept_bi().await?;
            ensure!(rx.read_to_end(1).await? == [seq]);
            tx.write_all(&[seq + 2]).await?;
            tx.finish()?;
            tx.stopped().await?;
        }
    }
    Ok(())
}

pub fn lan6(dial: bool) -> Result<()> {
    let ip = local()?;
    isolated(async {
        let ep = transport::builder(secret()?, ALPN)
            .clear_relay_transports()
            .clear_ip_transports()
            .bind_addr((ip, 0))?
            .bind()
            .await?;
        let addr = ep.bound_sockets()[0];
        ensure!(addr.ip() == ip && addr.port() >= 1024);
        emit(json!({"id":encode(ep.id().as_bytes()),"addr":addr}))?;
        let (send, recv) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let mut s = String::new();
            if matches!(
                std::io::stdin().lock().take(257).read_line(&mut s),
                Ok(1..=256)
            ) {
                let _ = send.send(s);
            }
        });
        let result = timeout(Duration::from_secs(20), async {
            let s = recv.await?;
            let (id, addr) = s.trim().split_once(' ').context("expected remote peer")?;
            let id = EndpointId::from_bytes(&parse::<32>(id)?)?;
            let remote = addr.parse::<std::net::SocketAddrV6>()?;
            ensure!(
                remote.port() >= 1024
                    && remote.scope_id() == 0
                    && *remote.ip() != ip
                    && same_net(*remote.ip(), ip)
                    && ep.id() != id
            );
            let target = TransportAddr::Ip(remote.into());
            // Both peers send on the exact same socket that receives.
            // Stateful firewalls may reject a purely passive listener.
            // Keep the connection initiated by the dial role for both streams.
            let outbound = ep.connect(EndpointAddr::from_parts(id, [target.clone()]), ALPN);
            let inbound =
                async { Ok::<_, anyhow::Error>(ep.accept().await.context("closed")?.await?) };
            let (out, inc) =
                tokio::try_join!(async { Ok::<_, anyhow::Error>(outbound.await?) }, inbound)?;
            for link in [&out, &inc] {
                ensure!(link.remote_id() == id && link.alpn() == ALPN);
            }
            let c = if dial { out } else { inc };
            ensure!(c.remote_id() == id && c.alpn() == ALPN);
            ensure!(
                c.paths()
                    .iter()
                    .any(|p| p.is_selected() && p.remote_addr() == &target)
            );
            ensure!(ep.metrics().socket.paths_relay.get() == 0);
            echo(&c, dial).await?;
            emit(json!({"ipv6":"ula","streams":2,"relay":false,"id_checked":true}))?;
            if !dial {
                c.closed().await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await;
        let m = &ep.metrics().socket;
        eprintln!(
            "LAN6 sent={} received={} direct={} relayed={}",
            m.send_ipv6.get(),
            m.recv_data_ipv6.get(),
            m.paths_direct.get(),
            m.paths_relay.get()
        );
        ep.close().await;
        result?
    })
}
