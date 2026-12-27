//! Classify effective networks without probing a gateway or consulting DNS.
//! All identifiers stay in memory. An inventory is only a wake-up hint.
use super::Change;
use ipconfig::{IfType, OperStatus};
use std::collections::BTreeSet;
use std::net::IpAddr;
use windows::Networking::Connectivity::NetworkInformation;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Path {
    adapter: String,
    source: IpAddr,
    gateway: Option<IpAddr>,
}

#[derive(Default)]
pub(super) struct Snapshot {
    paths: BTreeSet<Path>,
    before_down: BTreeSet<Path>,
    preferred: Option<(u128, u128)>,
}

struct Nic<'a> {
    id: &'a str,
    up: bool,
    kind: IfType,
    addresses: &'a [IpAddr],
    gateways: &'a [IpAddr],
}

fn usable(ip: IpAddr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !matches!(ip, IpAddr::V4(a) if a.is_link_local() || a.is_broadcast())
        && !matches!(ip, IpAddr::V6(a) if a.is_unicast_link_local())
}

// Use the driver description, never the editable Windows connection name.
// Only a gateway-less Ethernet segment needs this fallback classification.
fn virtual_driver(description: &str) -> bool {
    let name = description.to_ascii_lowercase();
    ["virtual", "hyper-v", "vmware", "tap-windows"]
        .iter()
        .any(|tag| name.contains(tag))
}

impl Snapshot {
    fn add(&mut self, nic: Nic<'_>, wired_connector: impl FnOnce() -> bool) {
        if !nic.up || nic.kind == IfType::SoftwareLoopback {
            return;
        }
        let mut routed = false;
        for &gateway in nic.gateways {
            // An IPv6 default router often has a link-local address.
            if gateway.is_unspecified() || gateway.is_loopback() || gateway.is_multicast() {
                continue;
            }
            for &source in nic.addresses {
                if source.is_ipv4() == gateway.is_ipv4() && usable(source) {
                    self.insert(nic.id, source, Some(gateway));
                    routed = true;
                }
            }
        }
        if routed || !nic.addresses.iter().copied().any(usable) {
            return;
        }
        // Keep real isolated LANs. A host-only virtual Ethernet segment
        // alone cannot justify dialling Internet contacts or public relays.
        if nic.kind == IfType::Ieee80211
            || (nic.kind == IfType::EthernetCsmacd && wired_connector())
        {
            for source in nic.addresses.iter().copied().filter(|ip| usable(*ip)) {
                self.insert(nic.id, source, None);
            }
        }
    }

    fn insert(&mut self, adapter: &str, ip: IpAddr, gateway: Option<IpAddr>) {
        let source = match ip {
            IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & (u128::MAX << 64)).into()),
            _ => ip,
        };
        self.paths.insert(Path {
            adapter: adapter.to_owned(),
            source,
            gateway,
        });
    }

    pub(super) fn online(&self) -> bool {
        !self.paths.is_empty()
    }

    // Do not tear down working sessions when NCSI fills in the profile
    // late, a secondary address rotates, or another adapter appears.
    pub(super) fn update(&mut self, mut next: Self) -> Option<Change> {
        let shared = !self.paths.is_disjoint(&next.paths);
        let replaced = matches!((self.preferred, next.preferred),
            (Some((a, old)), Some((b, new))) if a == b && old != new);
        if shared && next.preferred.is_none() {
            next.preferred = self.preferred;
        }
        let change = if !next.online() {
            // Remember only the most recent usable snapshot, even across a
            // burst of empty inventories. No address ever leaves this task.
            let online = self.online();
            next.before_down = std::mem::take(if online {
                &mut self.paths
            } else {
                &mut self.before_down
            });
            online.then_some(Change::Down)
        } else if !self.online() {
            Some(
                if !self.before_down.is_empty() && self.before_down.is_disjoint(&next.paths) {
                    Change::Moved
                } else {
                    Change::Up
                },
            )
        } else if shared {
            // A -> A+B -> B is still a handover when the original path
            // disappears. Don't promote a secondary just by observing it.
            next.paths.retain(|p| self.paths.contains(p));
            replaced.then_some(Change::Profile)
        } else {
            // DHCP sometimes publishes the on-link address before its gateway.
            // Promote the same interface/address without dropping a pending
            // exchange. Two *known*, distinct gateways still replace the path.
            let added_gateway = next.paths.iter().any(|p| {
                p.gateway.is_some()
                    && self.paths.contains(&Path {
                        adapter: p.adapter.clone(),
                        source: p.source,
                        gateway: None,
                    })
            });
            Some(if added_gateway {
                Change::Gateway
            } else {
                Change::Replaced
            })
        };
        *self = next;
        change
    }

    pub(super) fn read() -> Option<Self> {
        let mut state = Self::default();
        for nic in ipconfig::get_adapters().ok()? {
            state.add(
                Nic {
                    id: nic.adapter_name(),
                    kind: nic.if_type(),
                    up: nic.oper_status() == OperStatus::IfOperStatusUp,
                    addresses: nic.ip_addresses(),
                    gateways: nic.gateways(),
                },
                || {
                    let idx = nic.ipv6_if_index();
                    let vm = nic
                        .physical_address()
                        .and_then(|bytes| bytes.try_into().ok())
                        .map(netdev::net::mac::MacAddr::from_octets)
                        .is_some_and(|mac| netdev::net::db::oui::is_virtual_mac(&mac));
                    !vm && !virtual_driver(nic.description())
                        && idx != 0
                        && netdev::interface::flags::is_connector_present(idx)
                },
            );
        }
        if state.paths.iter().any(|path| path.gateway.is_some()) {
            state.paths.retain(|path| path.gateway.is_some());
        }
        state.preferred = NetworkInformation::GetInternetConnectionProfile()
            .and_then(|p| p.NetworkAdapter())
            .and_then(|a| {
                Ok((
                    a.NetworkAdapterId()?.to_u128(),
                    a.NetworkItem()?.NetworkId()?.to_u128(),
                ))
            })
            .ok();
        Some(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const V4: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 0, 42));
    const HOME: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 0, 1));
    const PHONE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 43, 1));

    fn inventory(up: bool, gateway: IpAddr) -> Snapshot {
        let mut s = Snapshot::default();
        for id in ["vm1", "vm2"] {
            s.add(
                Nic {
                    id,
                    up: true,
                    kind: IfType::EthernetCsmacd,
                    addresses: &[V4],
                    gateways: &[],
                },
                || false,
            );
        }
        s.add(
            Nic {
                id: "wifi",
                up,
                kind: IfType::Ieee80211,
                addresses: &[V4],
                gateways: &[gateway],
            },
            || false,
        );
        s
    }

    #[test]
    fn direct_network_inventory_and_noise() -> anyhow::Result<()> {
        assert!(virtual_driver("VMware Virtual Ethernet Adapter"));
        assert!(virtual_driver("Hyper-V Virtual Ethernet Adapter"));
        assert!(!virtual_driver("USB Ethernet"));
        let mut observed = inventory(true, HOME);
        assert!(observed.online());
        assert_eq!(observed.update(inventory(false, HOME)), Some(Change::Down));
        assert_eq!(observed.update(inventory(false, HOME)), None);
        assert_eq!(observed.update(inventory(true, HOME)), Some(Change::Up));
        let mut moved = inventory(true, PHONE);
        assert_eq!(moved.update(Snapshot::default()), Some(Change::Down));
        assert_eq!(moved.update(Snapshot::default()), None);
        assert_eq!(moved.update(inventory(true, HOME)), Some(Change::Moved));
        assert_eq!(moved.update(inventory(true, HOME)), None);
        assert_eq!(
            Snapshot::default().update(inventory(true, HOME)),
            Some(Change::Up)
        );
        let mut late = inventory(true, HOME);
        late.preferred = Some((9, 42));
        late.insert("wifi", "2001:db8::100".parse()?, Some("fe80::1".parse()?));
        assert_eq!(observed.update(late), None);
        assert_eq!(observed.update(inventory(true, HOME)), None);
        let mut other = inventory(true, HOME);
        other.preferred = Some((9, 43));
        assert_eq!(observed.update(other), Some(Change::Profile));
        assert_eq!(
            observed.update(inventory(true, PHONE)),
            Some(Change::Replaced)
        );

        let mut both = inventory(true, PHONE);
        both.insert("wifi", V4, Some(HOME));
        assert_eq!(observed.update(both), None);
        assert_eq!(
            observed.update(inventory(true, HOME)),
            Some(Change::Replaced)
        );

        let mut dhcp = Snapshot::default();
        dhcp.insert("wifi", V4, None);
        assert_eq!(dhcp.update(inventory(true, HOME)), Some(Change::Gateway));
        assert_eq!(dhcp.update(inventory(true, HOME)), None);
        assert_eq!(dhcp.update(inventory(true, PHONE)), Some(Change::Replaced));

        let mut lan = Snapshot::default();
        lan.add(
            Nic {
                id: "lan",
                up: true,
                kind: IfType::EthernetCsmacd,
                addresses: &[V4],
                gateways: &[],
            },
            || true,
        );
        assert!(lan.online());
        let mut tunnel = Snapshot::default();
        tunnel.add(
            Nic {
                id: "vpn",
                up: true,
                kind: IfType::Tunnel,
                addresses: &[V4],
                gateways: &[HOME],
            },
            || false,
        );
        assert!(tunnel.online());
        let ipv6 = |ip| {
            let mut s = Snapshot::default();
            s.insert("wifi", ip, Some("fe80::1".parse::<IpAddr>()?));
            Ok::<_, anyhow::Error>(s)
        };
        let mut v6 = ipv6("2001:db8::1".parse()?)?;
        assert_eq!(v6.update(ipv6("2001:db8::2".parse()?)?), None);
        assert_eq!(
            v6.update(ipv6("2001:db8:0:1::1".parse()?)?),
            Some(Change::Replaced)
        );
        Ok(())
    }
}
