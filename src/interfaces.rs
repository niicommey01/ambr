//! Reading per-interface traffic counters.

use std::collections::HashMap;
use sysinfo::Networks;

/// Traffic on one interface since the previous sample.
#[derive(Clone, Debug, PartialEq)]
pub struct InterfaceDelta {
    pub name: String,
    /// Whether this belongs in totals; see [`is_uplink`].
    pub counted: bool,
    pub rx: u64,
    pub tx: u64,
}

struct Known {
    counted: bool,
    last: (u64, u64),
}

pub struct InterfaceCounters {
    networks: Networks,
    known: HashMap<String, Known>,
}

impl InterfaceCounters {
    /// Start counting from now.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let networks = Networks::new_with_refreshed_list();
        let known = networks
            .iter()
            .map(|(name, data)| {
                let known = Known {
                    counted: is_uplink(name),
                    last: (data.total_received(), data.total_transmitted()),
                };
                (name.clone(), known)
            })
            .collect();
        Self { networks, known }
    }

    /// Traffic on every interface since the last call.
    pub fn sample(&mut self) -> Vec<InterfaceDelta> {
        self.networks.refresh(true);
        self.networks
            .iter()
            .map(|(name, data)| {
                // An interface that appeared since we started has counted from zero.
                let known = self.known.entry(name.clone()).or_insert_with(|| Known {
                    counted: is_uplink(name),
                    last: (0, 0),
                });
                let now = (data.total_received(), data.total_transmitted());
                let (rx, tx) = delta(known.last, now);
                known.last = now;
                InterfaceDelta {
                    name: name.clone(),
                    counted: known.counted,
                    rx,
                    tx,
                }
            })
            .collect()
    }
}

fn delta(last: (u64, u64), now: (u64, u64)) -> (u64, u64) {
    if now.0 < last.0 || now.1 < last.1 {
        // The counters restarted from zero, e.g. the adapter was unplugged and returned.
        now
    } else {
        (now.0 - last.0, now.1 - last.1)
    }
}

/// Whether an interface is a real link to the network, whose traffic belongs in totals.
///
/// Loopback traffic never leaves the machine. Traffic on VPN, container, bridge and
/// bonded interfaces also passes through a real link, so adding both would count it twice.
pub fn is_uplink(name: &str) -> bool {
    // Hardware (including virtual machines' network cards) has a device entry.
    #[cfg(target_os = "linux")]
    if !name.contains('/')
        && std::path::Path::new("/sys/class/net")
            .join(name)
            .join("device")
            .exists()
    {
        return true;
    }
    has_uplink_name(name)
}

/// The best guess from the name alone, e.g. for an adapter that is no longer present.
#[cfg(not(windows))]
fn has_uplink_name(name: &str) -> bool {
    // A dot marks a VLAN on top of another interface, e.g. `eth0.100`.
    const UPLINKS: [&str; 6] = ["en", "eth", "wl", "ww", "ppp", "usb"];
    !name.contains('.') && UPLINKS.iter().any(|prefix| name.starts_with(prefix))
}

#[cfg(windows)]
fn has_uplink_name(name: &str) -> bool {
    const VIRTUAL: [&str; 9] = [
        "loopback",
        "vethernet",
        "virtualbox",
        "vmware",
        "wireguard",
        "openvpn",
        "tailscale",
        "vpn",
        "tap-",
    ];
    let name = name.to_lowercase();
    !VIRTUAL.iter().any(|word| name.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn only_real_links_count() {
        for name in ["enp0s31f6", "eth0", "wlp0s20f3", "wwan0", "en0", "ppp0"] {
            assert!(has_uplink_name(name), "{name}");
        }
        for name in [
            "lo",
            "lo0",
            "docker0",
            "br-1a2b",
            "veth12",
            "virbr0",
            "tun0",
            "wg0",
            "utun3",
            "proton0",
            "tailscale0",
            "bond0",
            "eth0.100",
        ] {
            assert!(!has_uplink_name(name), "{name}");
        }
    }

    #[test]
    fn restarted_counters_count_from_zero() {
        assert_eq!(delta((100, 50), (150, 50)), (50, 0));
        assert_eq!(delta((100, 50), (7, 3)), (7, 3));
    }
}
