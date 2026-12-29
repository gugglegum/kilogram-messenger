//! Independent, opt-in IPv4 Binding measurements. Fixed destinations only.
//! STUN results are untrusted observations. Never import them as peer hints.
use super::*;
use std::net::SocketAddrV4;
use tokio::net::{UdpSocket, lookup_host};

const COOKIE: [u8; 4] = 0x2112_a442u32.to_be_bytes();
const A: (&str, u16) = ("stun.cloudflare.com", 3478);
const B: (&str, u16) = ("stun.l.google.com", 19302);
const C: (&str, u16) = ("global.stun.twilio.com", 3478);
type Addr = SocketAddrV4;
type Tx = [u8; 12];

pub(super) async fn live(
    ep: &Endpoint,
    start: Instant,
    reference: Option<Addr>,
    current: bool,
    rotated: bool,
) -> Result<()> {
    let mut results = Vec::new();
    for (name, server) in [("cloudflare", A), ("twilio", C)] {
        let mut nonce = [0; 12];
        getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("random unavailable"))?;
        let dst = resolve(server).await;
        let value = if let Some(addr) = dst
            && let Some(data) = ep.diagnostic_stun(addr, nonce).await
        {
            decode(&data, nonce, addr).and_then(|r| r.mapped)
        } else {
            None
        };
        emit(
            json!({"event":"live_stun","ms":start.elapsed().as_millis(),"server":name,
            "resolved":dst.is_some(),"reply":value.is_some(),"rotated":rotated,"current_qad":current,
            "same_qad":same(reference,value),"same_other":same(results.first().copied().flatten(),value)}),
        )?;
        results.push(value);
    }
    Ok(())
}

use iroh::endpoint::StunReply as Reply;

// Only after all direction trials. Independent scratch observations on the
// actual sockets do not become Iroh candidates or affect the measured rounds.
pub(super) async fn compare_pair(ep: &Endpoint, label: &str) -> Result<()> {
    async fn one(ep: &Endpoint, dst: Addr) -> Option<Reply> {
        let mut nonce = [0; 12];
        getrandom::fill(&mut nonce).ok()?;
        let data = ep.diagnostic_stun(dst, nonce).await?;
        decode(&data, nonce, dst)
    }
    let (Some(a), Some(b)) = tokio::join!(resolve(A), resolve(C)) else {
        return emit(json!({"event":"pair_dns_missing","socket":label}));
    };
    let mut last = None;
    for pass in 1..=2 {
        let before = ep.bound_sockets();
        let (x, y) = tokio::join!(one(ep, a), one(ep, b));
        let same_binding = before == ep.bound_sockets();
        let pair = x.zip(y);
        let result = pair.map(|(x, y)| Reply::compare((a, x), (b, y)));
        let values = pair.map(|(x, y)| (x.mapped, y.mapped));
        let repeated = values.zip(last).map(|(now, prior)| now == prior);
        last = values;
        emit(
            json!({"event":"pair_observation","socket":label,"pass":pass,
            "same_binding":same_binding,"repeated":repeated,"replies":u8::from(x.is_some())+u8::from(y.is_some()),
            "agree":result.map(|r|r.is_ok()),"conflict":result.and_then(|r|r.err()).map(|r|format!("{r:?}"))}),
        )?;
    }
    Ok(())
}

fn request(tx: Tx, change: u8) -> Vec<u8> {
    let mut bytes = vec![0, 1, 0, if change == 0 { 0 } else { 8 }];
    bytes.extend(COOKIE);
    bytes.extend(tx);
    if change != 0 {
        bytes.extend([0, 3, 0, 4, 0, 0, 0, change]);
    }
    bytes
}

fn decode(data: &[u8], tx: Tx, src: Addr) -> Option<Reply> {
    Reply::decode(data, tx, src)
}

async fn resolve(server: (&str, u16)) -> Option<Addr> {
    timeout(Duration::from_secs(3), lookup_host(server))
        .await
        .ok()?
        .ok()?
        .find_map(|s| match s {
            SocketAddr::V4(a) if external(&s) => Some(a),
            _ => None,
        })
}

// A server can advertise an alternate response source but cannot direct our
// outbound traffic there. CLASSIC Binding and CHANGE-REQUEST go to primary.
async fn binding(
    sock: &UdpSocket,
    dst: Option<Addr>,
    expect: Option<(Addr, u8)>,
    label: &str,
    start: Instant,
) -> Result<Reply> {
    let Some(dst) = dst else {
        emit(json!({"event":"stun","step":label,"status":"no_public_dns"}))?;
        return Ok(Reply::default());
    };
    let (src, change) = expect.unwrap_or((dst, 0));
    let mut tx = [0u8; 12];
    getrandom::fill(&mut tx).map_err(|_| anyhow::anyhow!("random unavailable"))?;
    let bytes = request(tx, change);
    let at = Instant::now();
    let mut buf = [0u8; 1500];
    let mut status = "timeout";
    let mut sent = 0;
    let mut ignored = 0;
    let mut reply = Reply::default();
    'attempt: for ms in [600, 1200] {
        if sock.send_to(&bytes, dst).await.ok() != Some(bytes.len()) {
            status = "send_failed";
            break;
        }
        sent += 1;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        while ignored < 32 {
            match tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
                Err(_) => break,
                Ok(Err(_)) => {
                    status = "receive_failed";
                    break 'attempt;
                }
                Ok(Ok((n, from))) => {
                    if from == SocketAddr::V4(src)
                        && let Some(r) = decode(&buf[..n], tx, src)
                    {
                        reply = r;
                        status = "ok";
                        break 'attempt;
                    }
                    ignored += 1;
                }
            }
        }
        if ignored == 32 {
            status = "discard_limit";
            break;
        }
    }
    emit(
        json!({"event":"stun","step":label,"status":status,"sent":sent,"ignored":ignored,
        "duration_ms":at.elapsed().as_millis(),"ms":start.elapsed().as_millis()}),
    )?;
    Ok(reply)
}

fn same(a: Option<Addr>, b: Option<Addr>) -> Option<bool> {
    Some(a? == b?)
}
fn same_ip(a: Option<Addr>, b: Option<Addr>) -> Option<bool> {
    Some(a?.ip() == b?.ip())
}

#[test]
fn direct_stun_binding_is_scoped_and_bounded() -> Result<()> {
    let tx = [47; 12];
    let src: Addr = "1.1.1.1:3478".parse()?;
    let mapped: Addr = "8.8.4.4:4660".parse()?;
    let mut packet = request(tx, 0);
    ensure!(packet.len() == 20 && request(tx, 6)[20..] == [0, 3, 0, 4, 0, 0, 0, 6]);
    packet[0] = 1;
    packet[3] = 44;
    // Unknown, padded attribute. XOR-MAPPED, RESPONSE-ORIGIN, OTHER-ADDRESS.
    packet.extend([0x80, 0x22, 0, 1, 7, 0, 0, 0]);
    packet.extend([0, 32, 0, 8, 0, 1, 0x33, 0x26, 0x29, 0x1a, 0xa0, 0x46]);
    packet.extend([0x80, 0x2b, 0, 8, 0, 1, 13, 150, 1, 1, 1, 1]);
    packet.extend([0x80, 0x2c, 0, 8, 0, 1, 13, 151, 1, 0, 0, 1]);
    let sample = decode(&packet, tx, src).context("valid binding")?;
    ensure!(sample.mapped == Some(mapped) && sample.other == Some("1.0.0.1:3479".parse()?));
    let independent: Addr = "9.9.9.9:3478".parse()?;
    let agree = |server, reply| Reply::consensus((src, sample), (server, reply));
    ensure!(agree(independent, sample) == Some(mapped));
    for server in [src, "1.1.1.2:3478".parse()?, "192.168.10.1:3478".parse()?] {
        ensure!(agree(server, sample).is_none());
    }
    let mut second = sample;
    use iroh::endpoint::StunConflict::*;
    ensure!(Reply::compare((src, sample), ("1.1.1.2:3478".parse()?, sample)) == Err(SameNetwork));
    for (ip, reason) in [
        (None, Invalid),
        (Some("8.8.4.4:4661".parse()?), Port),
        (Some("8.8.4.5:4660".parse()?), Ip),
        (Some("8.8.4.5:4661".parse()?), IpAndPort),
        (Some("192.168.10.1:4661".parse()?), Invalid),
    ] {
        second.mapped = ip;
        ensure!(agree(independent, second).is_none());
        ensure!(Reply::compare((src, sample), (independent, second)) == Err(reason));
    }
    let mut required = packet.clone();
    required[20] = 0;
    ensure!(decode(&required, tx, src).is_none());
    ensure!(same(sample.mapped, None).is_none());
    ensure!(decode(&packet, [0; 12], src).is_none() && decode(&packet, tx, mapped).is_none());
    for end in 0..packet.len() {
        ensure!(decode(&packet[..end], tx, src).is_none());
    }
    for index in [0, 3, 4, 22, 32] {
        let mut bad = packet.clone();
        bad[index] ^= 0xff;
        ensure!(decode(&bad, tx, src).is_none());
    }
    let mut duplicate = packet.clone();
    duplicate.extend(&packet[28..40]);
    duplicate[3] += 12;
    ensure!(decode(&duplicate, tx, src).is_none());
    packet.truncate(20);
    packet[3] = 12;
    packet.extend([0, 1, 0, 8, 0, 1, 0x12, 0x34, 8, 8, 4, 4]);
    ensure!(decode(&packet, tx, src).and_then(|r| r.mapped) == Some(mapped));
    packet[26] = 0;
    ensure!(decode(&packet, tx, src).is_none());
    packet[26] = 0x12;
    packet[28] = 10;
    ensure!(decode(&packet, tx, src).is_none());
    Ok(())
}
fn observed(ep: &Endpoint) -> Option<Addr> {
    ep.net_report().get()?.global_v4
}

async fn filtering(dst: Option<Addr>, start: Instant) -> Result<&'static str> {
    let Some(server) = dst else {
        return Ok("no_server");
    };
    // This socket has sent nothing to any alternate address or port.
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let first = binding(&sock, dst, None, "filter_base", start).await?;
    let Some(alt) = first
        .other
        .filter(|a| a.ip() != server.ip() && a.port() != server.port() && external(&(*a).into()))
    else {
        return Ok("no_alternate");
    };
    if binding(&sock, dst, Some((alt, 6)), "other_ip_port", start)
        .await?
        .mapped
        == first.mapped
    {
        return Ok("other_ip_port_received");
    }
    let port = Addr::new(*server.ip(), alt.port());
    if binding(&sock, dst, Some((port, 2)), "other_port", start)
        .await?
        .mapped
        == first.mapped
    {
        return Ok("other_port_received");
    }
    Ok("inconclusive")
}

// Short-lived control endpoint uses the same relay map but fresh UDP sockets.
// Never reset the original endpoint just to recover a missing observation.
pub(super) async fn control(start: Instant, local: Option<SocketAddr>) -> Result<Option<Addr>> {
    let mut builder =
        transport::builder(secret()?, CHECK).relay_mode(Network::internet().relay_mode());
    if let Some(local) = local {
        builder = builder.bind_addr(local)?;
    }
    let Ok(ep) = builder.bind().await else {
        emit(json!({"event":"control_bind_failed","reuse_port":local.is_some()}))?;
        return Ok(None);
    };
    if let Some(local) = local {
        ensure!(
            ep.bound_sockets().contains(&local),
            "control bound a different socket"
        );
    }
    let mut reports = ep.net_report();
    let _ = timeout(Duration::from_secs(9), async {
        while reports.get().is_none() {
            if reports.updated().await.is_err() {
                break;
            }
        }
    })
    .await;
    snapshot(
        &ep,
        if local.is_some() { "rebound" } else { "fresh" },
        start,
        None,
        "control",
    )?;
    let result = observed(&ep);
    ep.close().await;
    Ok(result)
}

// Only after releasing the original socket. Distinguish an exhausted endpoint
// from a problem tied to one source port. A fresh binding is not a lease check.
pub(super) async fn rebind(
    local: SocketAddr,
    first: Option<Addr>,
    rebound: Option<Addr>,
    start: Instant,
) -> Result<()> {
    let sock = match UdpSocket::bind(local).await {
        Ok(sock) => sock,
        Err(e) => return emit(json!({"event":"stun_rebind_failed","os":e.raw_os_error()})),
    };
    let check = binding(&sock, resolve(A).await, None, "original_port", start).await?;
    emit(
        json!({"event":"rebind","ms":start.elapsed().as_millis(),"rebound_qad":rebound.is_some(),
        "same_qad_mapping":same(first,rebound),"same_stun_mapping":same(first,check.mapped),
        "same_ip_original_stun":same_ip(first,check.mapped)}),
    )
}

pub(super) async fn compare(ep: &Endpoint, start: Instant) -> Result<()> {
    let (a, b, c) = tokio::join!(resolve(A), resolve(B), resolve(C));
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let first = binding(&sock, a, None, "cloudflare", start).await?;
    let second = binding(&sock, b, None, "google", start).await?;
    let third = binding(&sock, c, None, "twilio", start).await?;
    let samples = [(a, first), (b, second), (c, third)];
    let mut valid = samples.iter().copied().filter(|(_, r)| r.mapped.is_some());
    let (target, base) = valid.next().unwrap_or((a, first));
    let (other, alternate) = valid
        .find(|(dst, _)| dst.zip(target).is_some_and(|(x, y)| x.ip() != y.ip()))
        .unwrap_or_default();
    let again = binding(&sock, target, None, "repeat", start).await?;
    let quiet = Instant::now();
    let filter = if let Some((server, _)) = samples.into_iter().find(|(_, r)| r.other.is_some()) {
        filtering(server, start).await?
    } else {
        "not_advertised"
    };
    sleep_until((start + Duration::from_secs(10)).into()).await;
    let original = observed(ep);
    emit(json!({"event":"mapping","ms":start.elapsed().as_millis(),
        "distinct_destinations":other.is_some(),"different_port":target.zip(other).map(|(a,b)|a.port()!=b.port()),
        "same_ip":same_ip(base.mapped,alternate.mapped),"same_mapping":same(base.mapped,alternate.mapped),
        "cloudflare_twilio":same(first.mapped,third.mapped),"cloudflare_google":same(first.mapped,second.mapped),
        "twilio_google":same(third.mapped,second.mapped),
        "repeat_same":same(base.mapped,again.mapped),"filter":filter,
        "same_ip_qad":same_ip(original,again.mapped)}))?;

    sleep_until((quiet + Duration::from_secs(60)).into()).await;
    let quiet_ms = quiet.elapsed().as_millis();
    let after = binding(&sock, target, None, "after_idle", start).await?;
    let fresh = control(start, None).await?;
    let current = observed(ep);
    emit(
        json!({"event":"comparison","ms":start.elapsed().as_millis(),"quiet_ms":quiet_ms,
        "initial_qad":original.is_some(),"current_qad":current.is_some(),"fresh_qad":fresh.is_some(),
        "same_qad_mapping":same(original,current),"same_ip_fresh":same_ip(original,fresh),
        "idle_same_mapping":same(again.mapped,after.mapped),"same_ip_initial_stun":same_ip(original,after.mapped),
        "same_ip_current_stun":same_ip(current,after.mapped),"same_ip_fresh_stun":same_ip(fresh,after.mapped)}),
    )
}
