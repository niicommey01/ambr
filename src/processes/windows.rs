use super::{ProcessSnapshot, ProcessUsage, SharedProcessSnapshot, MIB};
use pnet::datalink::{self, Channel, Config};
use pnet::packet::{
    ethernet::EthernetPacket, ip::IpNextHeaderProtocols, ipv4::Ipv4Packet, ipv6::Ipv6Packet,
    tcp::TcpPacket, udp::UdpPacket, Packet,
};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    process::Command,
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const PORT_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const NAME_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
enum Proto {
    Tcp,
    Udp,
}

#[derive(Clone, Copy)]
enum Direction {
    Incoming,
    Outgoing,
}

struct PacketRecord {
    local_ip: IpAddr,
    local_port: u16,
    remote_ip: IpAddr,
    remote_port: u16,
    proto: Proto,
    dir: Direction,
    bytes: usize,
}

type PortKey = (Proto, IpAddr, u16, IpAddr, u16);

pub fn spawn_process_sampler(interval: Duration) -> SharedProcessSnapshot {
    let snapshot: SharedProcessSnapshot = Arc::new(Mutex::new(ProcessSnapshot::default()));

    let (tx, rx) = mpsc::channel::<PacketRecord>();
    {
        let snapshot = Arc::clone(&snapshot);
        thread::spawn(move || run_aggregator(rx, snapshot, interval));
    }
    spawn_pnet_producers(tx);

    snapshot
}

fn spawn_pnet_producers(tx: mpsc::Sender<PacketRecord>) {
    let ifaces: Vec<_> = datalink::interfaces()
        .into_iter()
        .filter(|i| i.is_up() && !i.is_loopback() && !i.ips.is_empty())
        .collect();

    if ifaces.is_empty() {
        return;
    }

    for iface in ifaces {
        let tx = tx.clone();
        thread::spawn(move || capture_on_interface(iface, tx));
    }
}

fn run_aggregator(
    rx: mpsc::Receiver<PacketRecord>,
    snapshot: SharedProcessSnapshot,
    snapshot_interval: Duration,
) {
    let mut port_map: HashMap<PortKey, (i32, String)> = HashMap::new();
    let mut pid_names: HashMap<i32, String> = HashMap::new();
    let mut pid_totals: HashMap<i32, (u64, u64, String)> = HashMap::new();
    let mut last_port_refresh = Instant::now();
    let mut last_name_refresh = Instant::now();
    let mut last_snapshot = Instant::now();

    loop {
        // Expensive: tasklist subprocess to resolve PID -> name
        if last_name_refresh.elapsed() >= NAME_REFRESH_INTERVAL {
            pid_names = get_pid_names();
            last_name_refresh = Instant::now();
        }

        // Cheap: netstat -ano to resolve socket -> PID
        if last_port_refresh.elapsed() >= PORT_REFRESH_INTERVAL {
            port_map = build_port_map(&pid_names);
            last_port_refresh = Instant::now();
        }

        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(rec) => {
                if let Some((pid, name)) = lookup_pid(&port_map, &rec).cloned() {
                    let entry = pid_totals.entry(pid).or_insert((0_u64, 0_u64, name));
                    match rec.dir {
                        Direction::Outgoing => entry.1 = entry.1.saturating_add(rec.bytes as u64),
                        Direction::Incoming => entry.0 = entry.0.saturating_add(rec.bytes as u64),
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }

        if last_snapshot.elapsed() >= snapshot_interval {
            let mut processes: Vec<ProcessUsage> = Vec::with_capacity(pid_totals.len());
            for (pid, (rx, tx, name)) in pid_totals.iter() {
                let rx_mib = *rx as f64 / MIB;
                let tx_mib = *tx as f64 / MIB;
                processes.push(ProcessUsage {
                    pid: *pid,
                    name: name.clone(),
                    rx_bytes: *rx,
                    tx_bytes: *tx,
                    rx_mib,
                    tx_mib,
                    total_mib: rx_mib + tx_mib,
                });
            }
            processes.sort_by(|a, b| {
                b.total_mib
                    .partial_cmp(&a.total_mib)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });

            if let Ok(mut guard) = snapshot.lock() {
                guard.processes = processes;
            }
            last_snapshot = Instant::now();
        }
    }
}

fn lookup_pid<'a>(
    port_map: &'a HashMap<PortKey, (i32, String)>,
    rec: &PacketRecord,
) -> Option<&'a (i32, String)> {
    let exact = port_map.get(&(
        rec.proto,
        rec.local_ip,
        rec.local_port,
        rec.remote_ip,
        rec.remote_port,
    ));
    if exact.is_some() {
        return exact;
    }
    if rec.proto == Proto::Udp {
        let unspecified = match rec.remote_ip {
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        };
        if let local @ Some(_) =
            port_map.get(&(rec.proto, rec.local_ip, rec.local_port, unspecified, 0))
        {
            return local;
        }
        if let wild @ Some(_) =
            port_map.get(&(rec.proto, unspecified, rec.local_port, unspecified, 0))
        {
            return wild;
        }
    }
    None
}

fn build_port_map(pid_names: &HashMap<i32, String>) -> HashMap<PortKey, (i32, String)> {
    let mut map = HashMap::new();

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

                    let key = (proto, local.0, local.1, remote.0, remote.1);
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

fn capture_on_interface(iface: datalink::NetworkInterface, tx: mpsc::Sender<PacketRecord>) {
    let mut local_v4 = Vec::new();
    let mut local_v6 = Vec::new();
    for ipnet in &iface.ips {
        match ipnet.ip() {
            IpAddr::V4(v4) => local_v4.push(v4),
            IpAddr::V6(v6) => local_v6.push(v6),
        }
    }

    let config = Config {
        read_timeout: Some(Duration::from_millis(200)),
        ..Config::default()
    };

    let (_, mut rx) = match datalink::channel(&iface, config) {
        Ok(Channel::Ethernet(txch, rxch)) => (txch, rxch),
        Ok(_) => return,
        Err(_) => return,
    };

    loop {
        match rx.next() {
            Ok(frame) => {
                if let Some(rec) = parse_packet(frame, &local_v4, &local_v6) {
                    let _ = tx.send(rec);
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
}

fn parse_packet(
    frame: &[u8],
    local_v4: &[Ipv4Addr],
    local_v6: &[Ipv6Addr],
) -> Option<PacketRecord> {
    let eth = EthernetPacket::new(frame)?;
    let payload = eth.payload();

    match eth.get_ethertype() {
        pnet::packet::ethernet::EtherTypes::Ipv4 => {
            let ip = Ipv4Packet::new(payload)?;
            let src = ip.get_source();
            let dst = ip.get_destination();
            let len = ip.payload().len();

            let (proto, sport, dport) = match ip.get_next_level_protocol() {
                IpNextHeaderProtocols::Tcp => {
                    let tcp = TcpPacket::new(ip.payload())?;
                    (Proto::Tcp, tcp.get_source(), tcp.get_destination())
                }
                IpNextHeaderProtocols::Udp => {
                    let udp = UdpPacket::new(ip.payload())?;
                    (Proto::Udp, udp.get_source(), udp.get_destination())
                }
                _ => return None,
            };

            if local_v4.contains(&src) {
                Some(PacketRecord {
                    local_ip: IpAddr::V4(src),
                    local_port: sport,
                    remote_ip: IpAddr::V4(dst),
                    remote_port: dport,
                    proto,
                    dir: Direction::Outgoing,
                    bytes: len,
                })
            } else if local_v4.contains(&dst) {
                Some(PacketRecord {
                    local_ip: IpAddr::V4(dst),
                    local_port: dport,
                    remote_ip: IpAddr::V4(src),
                    remote_port: sport,
                    proto,
                    dir: Direction::Incoming,
                    bytes: len,
                })
            } else {
                None
            }
        }
        pnet::packet::ethernet::EtherTypes::Ipv6 => {
            let ip = Ipv6Packet::new(payload)?;
            let src = ip.get_source();
            let dst = ip.get_destination();
            let len = ip.payload().len();

            let (proto, sport, dport) = match ip.get_next_header() {
                IpNextHeaderProtocols::Tcp => {
                    let tcp = TcpPacket::new(ip.payload())?;
                    (Proto::Tcp, tcp.get_source(), tcp.get_destination())
                }
                IpNextHeaderProtocols::Udp => {
                    let udp = UdpPacket::new(ip.payload())?;
                    (Proto::Udp, udp.get_source(), udp.get_destination())
                }
                _ => return None,
            };

            if local_v6.contains(&src) {
                Some(PacketRecord {
                    local_ip: IpAddr::V6(src),
                    local_port: sport,
                    remote_ip: IpAddr::V6(dst),
                    remote_port: dport,
                    proto,
                    dir: Direction::Outgoing,
                    bytes: len,
                })
            } else if local_v6.contains(&dst) {
                Some(PacketRecord {
                    local_ip: IpAddr::V6(dst),
                    local_port: dport,
                    remote_ip: IpAddr::V6(src),
                    remote_port: sport,
                    proto,
                    dir: Direction::Incoming,
                    bytes: len,
                })
            } else {
                None
            }
        }
        _ => None,
    }
}
