//! Routing choices belong to the local profile. No peer can supply a relay
//! URL, trigger address publication or promote a LAN contact to Internet mode.
use super::*;
use netdev::{interface::types::InterfaceType, ipnet::Ipv4Net};

#[derive(Clone, Copy)]
enum Mode {
    Fixed,
    Nearby(Option<Ipv4Net>),
    Internet,
}

#[derive(Clone, Copy)]
pub struct Network {
    pub(super) bind: Ipv4Addr,
    pub(super) peer: Ipv4Addr,
    mode: Mode,
    #[cfg(all(test, feature = "direct-tests"))]
    pub(super) relay_port: Option<u16>,
    #[cfg(all(test, feature = "direct-tests"))]
    pub(super) second_relay_port: Option<u16>,
}

impl Network {
    pub fn local() -> Self {
        Self {
            bind: Ipv4Addr::LOCALHOST,
            peer: Ipv4Addr::LOCALHOST,
            mode: Mode::Fixed,
            #[cfg(all(test, feature = "direct-tests"))]
            relay_port: None,
            #[cfg(all(test, feature = "direct-tests"))]
            second_relay_port: None,
        }
    }
    pub fn lan(bind: Ipv4Addr, peer: Ipv4Addr) -> Result<Self> {
        ensure!(
            bind.is_private()
                && peer.is_private()
                && bind != peer
                && !matches!(peer.octets()[3], 0 | 255),
            "two different private IPv4 addresses required"
        );
        Ok(Self {
            bind,
            peer,
            mode: Mode::Fixed,
            #[cfg(all(test, feature = "direct-tests"))]
            relay_port: None,
            #[cfg(all(test, feature = "direct-tests"))]
            second_relay_port: None,
        })
    }

    pub fn nearby() -> Result<Self> {
        let adapter = adapter(None).context("no suitable local network")?;
        Ok(Self::nearby_profile(adapter.addr(), Some(adapter)))
    }

    fn nearby_profile(bind: Ipv4Addr, net: Option<Ipv4Net>) -> Self {
        Self {
            bind,
            peer: Ipv4Addr::UNSPECIFIED,
            mode: Mode::Nearby(net),
            #[cfg(all(test, feature = "direct-tests"))]
            relay_port: None,
            #[cfg(all(test, feature = "direct-tests"))]
            second_relay_port: None,
        }
    }

    /// The two all-zero address fields in DPAPI identify an Internet profile.
    /// No IP or port needs to survive a move to a new network.
    pub fn internet() -> Self {
        Self {
            bind: Ipv4Addr::UNSPECIFIED,
            peer: Ipv4Addr::UNSPECIFIED,
            mode: Mode::Internet,
            #[cfg(all(test, feature = "direct-tests"))]
            relay_port: None,
            #[cfg(all(test, feature = "direct-tests"))]
            second_relay_port: None,
        }
    }

    pub(super) fn restore(bind: Ipv4Addr, peer: Ipv4Addr) -> Result<Self> {
        if bind.is_loopback() && bind == Ipv4Addr::LOCALHOST && bind == peer {
            Ok(Self::local())
        } else if bind.is_unspecified() && peer.is_unspecified() {
            Ok(Self::internet())
        } else if bind.is_private() && peer.is_unspecified() {
            Ok(Self::nearby_profile(bind, adapter(Some(bind))))
        } else {
            Self::lan(bind, peer)
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self.mode {
            Mode::Fixed if self.bind.is_loopback() => "local",
            Mode::Fixed => "fixed",
            Mode::Nearby(Some(_)) => "nearby",
            Mode::Nearby(None) => "offline",
            Mode::Internet => "internet",
        }
    }

    pub(super) fn local_ip(self) -> Ipv4Addr {
        match self.mode {
            Mode::Nearby(Some(net)) => net.addr(),
            Mode::Nearby(None) => Ipv4Addr::LOCALHOST,
            _ => self.bind,
        }
    }

    pub(super) fn uses_relay(self) -> bool {
        matches!(self.mode, Mode::Internet)
    }
    pub(super) fn relay_mode(self) -> iroh::RelayMode {
        if !self.uses_relay() {
            return iroh::RelayMode::Disabled;
        }
        #[cfg(all(test, feature = "direct-tests"))]
        if let Some(port) = self.relay_port {
            let Ok(url) = format!("http://127.0.0.1:{port}/").parse::<iroh::RelayUrl>() else {
                return iroh::RelayMode::Disabled;
            };
            if let Some(other) = self.second_relay_port {
                let Ok(second) = format!("http://127.0.0.1:{other}/").parse::<iroh::RelayUrl>()
                else {
                    return iroh::RelayMode::Disabled;
                };
                return iroh::RelayMode::custom([url, second]);
            }
            return iroh::RelayMode::custom([url]);
        }
        iroh::RelayMode::Default
    }

    pub(super) fn nearby_active(self) -> bool {
        matches!(self.mode, Mode::Nearby(Some(_)))
    }

    // On disk and on the signed wire, 0.0.0.0:1 is a tag for EndpointId-only
    // addressing. It is never passed to an IP transport as a destination.
    pub(super) fn compatible(self, addr: Ipv4Addr, port: u16) -> bool {
        match self.mode {
            Mode::Internet => addr.is_unspecified() && port == 1,
            Mode::Fixed => self.peer == addr && port != 0,
            Mode::Nearby(_) => addr.is_private() && port >= 1024,
        }
    }

    pub(super) fn allows(self, addr: Ipv4Addr, port: u16) -> bool {
        self.compatible(addr, port)
            && match self.mode {
                Mode::Nearby(Some(net)) => unicast(net, addr) && addr != net.addr(),
                Mode::Nearby(None) => false,
                _ => true,
            }
    }
}

fn unicast(net: Ipv4Net, ip: Ipv4Addr) -> bool {
    ip.is_private() && net.contains(&ip) && net.network() != ip && net.broadcast() != ip
}

fn adapter(preferred: Option<Ipv4Addr>) -> Option<Ipv4Net> {
    let mut candidates = Vec::new();
    for nic in netdev::get_interfaces() {
        if !nic.is_up()
            || nic.is_loopback()
            || nic.is_tun()
            || !matches!(
                nic.if_type,
                InterfaceType::Ethernet | InterfaceType::Wireless80211
            )
        {
            continue;
        }
        let physical = nic.is_physical();
        for net in nic.ipv4.iter().copied() {
            if unicast(net, net.addr()) {
                let gateway = nic
                    .gateway
                    .as_ref()
                    .is_some_and(|g| g.ipv4.iter().any(|ip| net.contains(ip)));
                candidates.push((
                    (
                        Some(net.addr()) != preferred,
                        !gateway,
                        !physical,
                        nic.index,
                        net.addr(),
                    ),
                    net,
                ));
            }
        }
    }
    candidates
        .into_iter()
        .min_by_key(|(score, _)| *score)
        .map(|(_, net)| net)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_network_boundaries_and_offline() -> Result<()> {
        let local = Ipv4Addr::new(192, 168, 7, 130);
        let remote = Ipv4Addr::new(192, 168, 7, 131);
        let net = Network::nearby_profile(local, Some(Ipv4Net::new(local, 25)?));
        let offline = Network::nearby_profile(local, None);
        assert!(net.allows(remote, 30970));
        assert!(offline.compatible(remote, 30970));
        assert!(!offline.allows(remote, 30970));
        assert!(!net.allows(remote, 443));
        for ip in [
            local,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(192, 168, 7, 128),
            Ipv4Addr::new(192, 168, 7, 255),
            Ipv4Addr::new(192, 168, 7, 12),
            Ipv4Addr::new(203, 0, 113, 6),
        ] {
            assert!(!net.allows(ip, 30970));
        }
        let auto = Network::restore(Ipv4Addr::UNSPECIFIED, Ipv4Addr::UNSPECIFIED)?;
        assert!(auto.uses_relay() && auto.allows(Ipv4Addr::UNSPECIFIED, 1));
        assert!(!auto.allows(remote, 30970) && !auto.allows(Ipv4Addr::UNSPECIFIED, 443));
        assert!(!net.uses_relay() && !offline.uses_relay() && !Network::local().uses_relay());
        assert!(Network::restore(Ipv4Addr::UNSPECIFIED, remote).is_err());
        Ok(())
    }
}
