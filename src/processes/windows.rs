use super::capture::{self, port_key, PortMap, Proto, SocketResolver};
use super::{ProcessSnapshot, SharedProcessSnapshot};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const NAME_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

pub fn spawn_process_sampler(interval: Duration) -> SharedProcessSnapshot {
    let snapshot: SharedProcessSnapshot = Arc::new(Mutex::new(ProcessSnapshot::default()));
    capture::spawn(Arc::clone(&snapshot), interval, NetstatResolver::default());
    snapshot
}

#[derive(Default)]
struct NetstatResolver {
    names: HashMap<i32, String>,
    last_names: Option<Instant>,
}

impl SocketResolver for NetstatResolver {
    const MIN_INTERVAL: Duration = Duration::from_secs(1);

    fn resolve(&mut self) -> PortMap {
        // Expensive: tasklist subprocess to resolve PID -> name
        if self
            .last_names
            .is_none_or(|t| t.elapsed() >= NAME_REFRESH_INTERVAL)
        {
            self.names = get_pid_names();
            self.last_names = Some(Instant::now());
        }
        build_port_map(&self.names)
    }
}

fn build_port_map(pid_names: &HashMap<i32, String>) -> PortMap {
    let mut map = PortMap::new();

    if let Ok(output) = Command::new("netstat").args(["-ano"]).output() {
        if let Ok(text) = String::from_utf8(output.stdout) {
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with("Proto") || line.starts_with("Active") {
                    continue;
                }

                let fields: Vec<&str> = line.split_whitespace().collect();
                if fields.len() < 4 {
                    continue;
                }

                let proto = match fields[0] {
                    "TCP" | "TCP6" => Proto::Tcp,
                    "UDP" | "UDP6" => Proto::Udp,
                    _ => continue,
                };

                let local_addr = fields[1];
                let remote_addr = fields[2];

                let pid: i32 = match proto {
                    Proto::Tcp if fields.len() >= 5 => fields[4].parse().unwrap_or(0),
                    Proto::Udp if fields.len() >= 4 => fields[3].parse().unwrap_or(0),
                    _ => continue,
                };

                if pid <= 0 {
                    continue;
                }

                let name = pid_names
                    .get(&pid)
                    .cloned()
                    .unwrap_or_else(|| pid.to_string());

                if let Some(local) = parse_socket_addr(local_addr) {
                    let remote = if remote_addr == "*:*" {
                        (IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
                    } else {
                        parse_socket_addr(remote_addr)
                            .unwrap_or((IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
                    };

                    let key = port_key(proto, local.into(), remote.into());
                    map.entry(key).or_insert((pid, name));
                }
            }
        }
    }

    map
}

fn get_pid_names() -> HashMap<i32, String> {
    let mut map = HashMap::new();

    if let Ok(output) = Command::new("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .output()
    {
        if let Ok(text) = String::from_utf8(output.stdout) {
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                // CSV format: "ProcessName","PID","SessionName","Session#","MemUsage"
                let parts: Vec<&str> = line.split("\",\"").collect();
                if parts.len() < 2 {
                    continue;
                }
                let name = parts[0].trim_start_matches('"').to_string();
                let pid: i32 = parts[1].trim_end_matches('"').parse().unwrap_or(0);
                if pid > 0 {
                    map.entry(pid).or_insert(name);
                }
            }
        }
    }

    map
}

fn parse_socket_addr(s: &str) -> Option<(IpAddr, u16)> {
    // Windows netstat formats: "192.168.1.1:54321", "[::1]:53"
    // UDP wildcard: "*:*" — handled by caller

    if let Some(pos) = s.rfind(':') {
        let ip_str = &s[..pos];
        let port_str = &s[pos + 1..];
        let port: u16 = port_str.parse().ok()?;

        let ip = if ip_str == "0.0.0.0" || ip_str.is_empty() {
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
