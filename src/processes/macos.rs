use super::capture::{self, port_key, PortMap, Proto, SocketResolver};
use super::{ProcessSnapshot, SharedProcessSnapshot};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

pub fn spawn_process_sampler(interval: Duration) -> SharedProcessSnapshot {
    let snapshot: SharedProcessSnapshot = Arc::new(Mutex::new(ProcessSnapshot::default()));
    capture::spawn(Arc::clone(&snapshot), interval, LsofResolver);
    snapshot
}

struct LsofResolver;

impl SocketResolver for LsofResolver {
    const MIN_INTERVAL: Duration = Duration::from_secs(1);

    fn resolve(&mut self) -> PortMap {
        build_port_map()
    }
}

fn build_port_map() -> PortMap {
    let mut map = PortMap::new();

    if let Ok(output) = Command::new("lsof")
        .args(["-iTCP", "-sTCP:ESTABLISHED", "-P", "-n", "-F", "pcn"])
        .output()
    {
        if let Ok(text) = String::from_utf8(output.stdout) {
            parse_lsof_output(&text, Proto::Tcp, &mut map);
        }
    }

    if let Ok(output) = Command::new("lsof")
        .args(["-iUDP", "-P", "-n", "-F", "pcn"])
        .output()
    {
        if let Ok(text) = String::from_utf8(output.stdout) {
            parse_lsof_output(&text, Proto::Udp, &mut map);
        }
    }

    map
}

fn parse_lsof_output(text: &str, proto: Proto, map: &mut PortMap) {
    let mut current_pid: Option<i32> = None;
    let mut current_name: Option<String> = None;

    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            continue;
        }
        let tag = chars[0];
        let value: String = chars[1..].iter().collect();

        match tag {
            'p' => {
                current_pid = value.parse().ok();
                current_name = None;
            }
            'c' => {
                current_name = Some(value);
            }
            'n' => {
                if let Some(pid) = current_pid {
                    if let Some((local, remote)) = parse_lsof_address(&value) {
                        let name = current_name.clone().unwrap_or_else(|| pid.to_string());
                        let key = port_key(proto, local.into(), remote.into());
                        map.entry(key).or_insert((pid, name));
                    }
                }
            }
            _ => {}
        }
    }
}

fn parse_lsof_address(address: &str) -> Option<((IpAddr, u16), (IpAddr, u16))> {
    // lsof formats: "192.168.1.1:54321->93.184.216.34:443" (TCP)
    //              "192.168.1.1:54321" (UDP, no remote)
    //              "*:5353" (wildcard)
    //              "[::1]:53->[::1]:12345" (IPv6)

    let arrow = address.find("->");
    let (local_str, remote_str) = if let Some(pos) = arrow {
        (&address[..pos], Some(&address[pos + 2..]))
    } else {
        (address, None)
    };

    let local = parse_socket_addr(local_str)?;

    let remote = if let Some(r) = remote_str {
        parse_socket_addr(r).unwrap_or((IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
    } else {
        (IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };

    Some((local, remote))
}

fn parse_socket_addr(s: &str) -> Option<(IpAddr, u16)> {
    // Handles: "192.168.1.1:54321", "*:5353", "[::1]:53"
    if let Some(pos) = s.rfind(':') {
        let ip_str = &s[..pos];
        let port_str = &s[pos + 1..];
        let port: u16 = port_str.parse().ok()?;

        let ip = if ip_str.is_empty() || ip_str == "*" {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else if ip_str.starts_with('[') && ip_str.ends_with(']') {
            let inner = &ip_str[1..ip_str.len() - 1];
            inner.parse::<Ipv6Addr>().ok().map(IpAddr::V6)?
        } else {
            ip_str.parse::<IpAddr>().ok()?
        };

        Some((ip, port))
    } else {
        None
    }
}
