//! All sockets and service URLs stay on loopback. OUTSIDE appears as data
//! inside gateway replies only and is never dialled.
use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
const HERE: Ipv4Addr = Ipv4Addr::LOCALHOST;
const OUTSIDE: Ipv4Addr = Ipv4Addr::new(8, 8, 8, 8);
const LOCAL: SocketAddrV4 = SocketAddrV4::new(HERE, 50942);

fn v4(a: SocketAddr) -> Result<SocketAddrV4> {
    match a {
        SocketAddr::V4(a) => Ok(a),
        _ => anyhow::bail!("expected v4"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Accept,
    Double,
    Mismatch,
    TooLong,
}

async fn udp(method: PortMethod, case: Case) -> Result<()> {
    let gw = UdpSocket::bind((HERE, 0)).await?;
    let gateway = v4(gw.local_addr()?)?;
    let server = async {
        let mut buf = [0; 128];
        let (n, from) = gw.recv_from(&mut buf).await?;
        ensure!(from.ip().is_loopback() && buf[..n] == [0, 0]);
        let mut reply = [0u8; 12];
        reply[1] = 128;
        let ip = if case == Case::Double {
            Ipv4Addr::new(100, 65, 21, 19)
        } else {
            OUTSIDE
        };
        reply[8..].copy_from_slice(&ip.octets());
        gw.send_to(&reply, from).await?;
        if case == Case::Double {
            return Ok::<_, anyhow::Error>(());
        }
        let (n, client) = gw.recv_from(&mut buf).await?;
        let life = if case == Case::TooLong { 600u32 } else { 120 };
        let delete = if method == PortMethod::Pcp {
            ensure!(n == 60 && buf[..4] == [2, 1, 0, 0] && buf[36..40] == [17, 0, 0, 0]);
            ensure!(
                buf[4..8] == 300u32.to_be_bytes() && buf[8..24] == HERE.to_ipv6_mapped().octets()
            );
            ensure!(buf[40..42] == LOCAL.port().to_be_bytes() && buf[42..44] == [0, 0]);
            ensure!(buf[44..60] == Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().octets());
            let mut del = buf[..n].to_vec();
            del[4..8].fill(0);
            del[42..44].copy_from_slice(&53217u16.to_be_bytes());
            del[44..].copy_from_slice(&OUTSIDE.to_ipv6_mapped().octets());
            let mut res = del.clone();
            res[1] = 129;
            res[4..8].copy_from_slice(&life.to_be_bytes());
            res[8..24].fill(0);
            if case == Case::Mismatch {
                res[24] ^= 1;
            }
            gw.send_to(&res, client).await?;
            del
        } else {
            ensure!(
                client == from
                    && n == 12
                    && buf[..4] == [0, 1, 0, 0]
                    && buf[4..6] == LOCAL.port().to_be_bytes()
            );
            ensure!(buf[6..8] == [0, 0] && buf[8..12] == 300u32.to_be_bytes());
            let mut res = [0; 16];
            res[1] = 129;
            res[8..10].copy_from_slice(&buf[4..6]);
            res[10..12].copy_from_slice(&53217u16.to_be_bytes());
            res[12..].copy_from_slice(&life.to_be_bytes());
            if case == Case::Mismatch {
                res[9] ^= 1;
            }
            gw.send_to(&res, client).await?;
            let mut del = buf[..n].to_vec();
            del[8..].fill(0);
            del
        };
        if case != Case::Mismatch {
            let (n, peer) = gw.recv_from(&mut buf).await?;
            ensure!(peer == client && buf[..n] == delete);
        }
        Ok(())
    };
    let client = async {
        let start = Clock::now();
        match (case, datagram(method, LOCAL, gateway, OUTSIDE).await) {
            (Case::Accept, Ok(lease)) => {
                ensure!(lease.external == SocketAddrV4::new(OUTSIDE, 53217));
                ensure!((lease.until - start).as_secs() == 120);
                lease.release().await;
            }
            (Case::Double, Err("nested_nat"))
            | (Case::Mismatch, Err("mismatch"))
            | (Case::TooLong, Err("long_lease")) => {}
            (_, Err(e)) => anyhow::bail!("unexpected gateway result {e}"),
            _ => anyhow::bail!("unexpected mapping"),
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(server, client)?;
    ensure!(
        matches!(gw.try_recv_from(&mut [0u8; 128]),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock)
    );
    Ok(())
}

fn scpd(short: bool) -> String {
    let keys = [
        "RemoteHost",
        "ExternalPort",
        "Protocol",
        "InternalPort",
        "InternalClient",
        "Enabled",
        "PortMappingDescription",
        "LeaseDuration",
    ];
    let mut result = String::from("<scpd><actionList>");
    for (name, len) in [
        ("GetExternalIPAddress", 0),
        ("AddPortMapping", if short { 7 } else { 8 }),
        ("DeletePortMapping", 3),
    ] {
        result.push_str(&format!("<action><name>{name}</name><argumentList>"));
        for k in &keys[..len] {
            result.push_str(&format!(
                "<argument><name>New{k}</name><direction>in</direction></argument>"
            ));
        }
        result.push_str("</argumentList></action>");
    }
    result + "</actionList></scpd>"
}

async fn igd(short: bool) -> Result<()> {
    let discovery = UdpSocket::bind((HERE, 0)).await?;
    let gateway = v4(discovery.local_addr()?)?;
    let http = TcpListener::bind((HERE, 0)).await?;
    let server = async {
        let mut buf = [0; 2048];
        let (n, from) = discovery.recv_from(&mut buf).await?;
        ensure!(from.ip().is_loopback() && buf[..n].starts_with(b"M-SEARCH "));
        let desc = format!(
            "HTTP/1.1 200 OK\r\nLOCATION: http://{}/root.xml\r\n\r\n",
            http.local_addr()?
        );
        discovery.send_to(desc.as_bytes(), from).await?;
        let mut port = 0;
        for i in 0..if short { 2 } else { 5 } {
            let (mut sock, remote) = http.accept().await?;
            ensure!(remote.ip().is_loopback());
            let mut data = Vec::new();
            let req = loop {
                let n = sock.read(&mut buf).await?;
                ensure!(n > 0 && data.len() < 16384);
                data.extend_from_slice(&buf[..n]);
                let text = std::str::from_utf8(&data)?;
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let size = head
                        .lines()
                        .filter_map(|s| s.split_once(':'))
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .map_or(Ok(0), |(_, v)| v.trim().parse::<usize>())?;
                    if body.len() >= size {
                        break text;
                    }
                }
            };
            let body = match i {
                0 => {
                    ensure!(req.starts_with("GET /root.xml "));
                    "<root><device><serviceList><service><serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType><controlURL>/control</controlURL><SCPDURL>/schema</SCPDURL></service></serviceList></device></root>".to_owned()
                }
                1 => {
                    ensure!(req.starts_with("GET /schema "));
                    scpd(short)
                }
                2 => {
                    ensure!(req.contains("GetExternalIPAddress"));
                    format!(
                        "<Envelope><Body><GetExternalIPAddressResponse><NewExternalIPAddress>{OUTSIDE}</NewExternalIPAddress></GetExternalIPAddressResponse></Body></Envelope>"
                    )
                }
                3 | 4 => {
                    let op = if i == 3 {
                        "AddPortMapping"
                    } else {
                        "DeletePortMapping"
                    };
                    ensure!(
                        req.starts_with("POST /control ")
                            && req.contains(op)
                            && req.contains("<NewProtocol>UDP</NewProtocol>")
                    );
                    let p = req
                        .split_once("<NewExternalPort>")
                        .context("port")?
                        .1
                        .split('<')
                        .next()
                        .context("missing port")?
                        .parse::<u16>()?;
                    if i == 3 {
                        ensure!(
                            p >= 1024
                                && req.contains("<NewLeaseDuration>300</NewLeaseDuration>")
                                && req.contains("<NewInternalClient>127.0.0.1</NewInternalClient>")
                                && req.contains("<NewInternalPort>50942</NewInternalPort>")
                        );
                        port = p;
                    } else {
                        ensure!(p == port);
                    }
                    format!("<Envelope><Body><{op}Response/></Body></Envelope>")
                }
                _ => unreachable!(),
            };
            sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let client = async {
        match upnp(LOCAL, gateway, OUTSIDE).await {
            Ok(grant) if !short => grant.release().await,
            Err("incomplete_schema") if short => {}
            Err(reason) => anyhow::bail!("UPnP {reason}"),
            _ => anyhow::bail!("accepted missing lease duration"),
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(server, client)?;
    Ok(())
}

// Exercise the real endpoint address actor. Inject a loopback grant only
// after validation so the test cannot contact the system gateway.
async fn lifecycle() -> Result<()> {
    let mut report = iroh::endpoint::NetReportConfig::minimal();
    report.loopback_nat_lab = true;
    let ep = transport::builder(iroh::SecretKey::from_bytes(&[107; 32]), transport::ALPN)
        .clear_ip_transports()
        .clear_relay_transports()
        .bind_addr((HERE, 0))?
        .net_report_config(report)
        .bind()
        .await?;
    let result=async {
        let gw=UdpSocket::bind((HERE,0)).await?;
        let external=v4(gw.local_addr()?)?;
        let port=ep.bound_sockets()[0].port();
        let mut manager=Manager::default();
        ensure!(matches!(manager.request_on(PortMethod::Upnp,false,Some(&ep),None).await,Event::PortMapping{state:"disabled"}));
        let test_router=Router{index:0,local:HERE,gateway:HERE,primary:false,fingerprint:blake3::hash(b"isolated")};
        for (key,expires) in [("old",Clock::now()),("valid",Clock::now()+Duration::from_secs(30))]{
            manager.choices.insert(key.into(),(test_router,expires));
            let event=manager.request_on(PortMethod::NatPmp,true,Some(&ep),Some(key.into())).await;
            if key=="old"{
                ensure!(matches!(event,Event::PortMapping{state:"stale"}));
            }else{
                ensure!(matches!(event,Event::PortMapping{state:"pending"}));
            }
        }
        ensure!(manager.cancel(false).await && manager.request.is_none());
        ensure!(matches!(manager.request_on(PortMethod::Pcp,true,Some(&ep),Some("valid".into())).await,Event::PortMapping{state:"stale"}));
        manager.choices.insert("choice".into(),(test_router,Clock::now()+Duration::from_secs(30)));
        ensure!(manager.cancel(false).await && manager.choices.is_empty());
        for expire in [false,true] {
            let socket=UdpSocket::bind((HERE,0)).await?;
            socket.connect(external).await?;
            let grant=Grant{external,until:Clock::now()+Duration::from_secs(60),
                cleanup:Cleanup::Datagram(socket,vec![0])};
            manager.publish(Active{ep:ep.clone(),router:test_router,local_port:port,grant}).await;
            let mut addrs=ep.watch_addr();
            let listed=||ep.addr().ip_addrs().any(|a| *a==SocketAddr::V4(external));
            while !listed(){addrs.updated().await?;}
            ensure!(matches!(manager.request_on(PortMethod::Pcp,true,Some(&ep),None).await,Event::PortMapping{state:"busy"}));
            if expire {
                manager.active.as_mut().context("missing grant")?.grant.until=Clock::now();
                let result=manager.next().await;
                ensure!(matches!(manager.apply(result).await,Event::PortMapping{state:"expired"}));
            } else {
                ensure!(manager.cancel(false).await);
            }
            while listed(){addrs.updated().await?;}
            ensure!(!manager.cancel(false).await && manager.request.is_none());
            ensure!(matches!(gw.try_recv_from(&mut [0u8;32]),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        }
        Ok::<_,anyhow::Error>(())
    }.await;
    ep.close().await;
    result
}

#[test]
#[ignore = "integration"]
fn direct_short_udp_lease() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            timeout(Duration::from_secs(8), async {
                let mut manager = Manager::default();
                ensure!(matches!(
                    manager.request_on(PortMethod::Pcp, false, None, None).await,
                    Event::PortMapping { state: "disabled" }
                ));
                ensure!(!manager.cancel(false).await);
                ensure!(matches!(
                    manager.adapters(false).await,
                    Event::PortMapping { state: "disabled" }
                ));
                ensure!(verify_exit(OUTSIDE, [Some(OUTSIDE), None]).is_ok());
                ensure!(verify_exit(OUTSIDE, [None, None]) == Err("no_observation"));
                ensure!(verify_exit(OUTSIDE, [Some(OUTSIDE), Some(HERE)]) == Err("different_wan"));
                ensure!(
                    serde_json::from_str::<Command>(
                        r#"{"op":"map_udp","trusted":true,"method":"pcp","port":9999}"#
                    )
                    .is_err()
                );
                for method in [PortMethod::Pcp, PortMethod::NatPmp] {
                    for case in [Case::Accept, Case::Double, Case::Mismatch, Case::TooLong] {
                        udp(method, case).await?;
                    }
                }
                igd(true).await?;
                igd(false).await?;
                lifecycle().await?;
                Ok::<_, anyhow::Error>(())
            })
            .await?
        })
}
