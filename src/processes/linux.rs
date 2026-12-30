use super::{ProcessSnapshot, ProcessUsage, SharedProcessSnapshot, MIB};
#[cfg(feature = "ebpf")]
use crate::ebpf;
use pnet::datalink::{self, Channel, Config};
use pnet::packet::{
    ethernet::EthernetPacket, ip::IpNextHeaderProtocols, ipv4::Ipv4Packet, ipv6::Ipv6Packet,
    tcp::TcpPacket, udp::UdpPacket, Packet,
};
use procfs::{
    net,
    process::{all_processes, FDTarget},
};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const INODE_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const PORT_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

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

    #[cfg(feature = "ebpf")]
    if let Err(e) = ebpf::spawn_ebpf_process_sampler(Arc::clone(&snapshot)) {
        eprintln!("ambr: eBPF sampler unavailable, falling back to packet capture: {e}");
    } else {
        return snapshot;
    }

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
        // tx drops here, channel disconnects → aggregator exits → empty snapshot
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
    let mut inode_map: HashMap<u64, (i32, String)> = HashMap::new();
    let mut port_map: HashMap<PortKey, (i32, String)> = HashMap::new();
    let mut pid_totals: HashMap<i32, (u64, u64, String)> = HashMap::new();
    let mut last_inode_refresh = Instant::now();
    let mut last_port_refresh = Instant::now();
    let mut last_snapshot = Instant::now();

    loop {
        // Expensive: iterate all /proc/[pid]/fd/ to map inodes → PIDs
        if last_inode_refresh.elapsed() >= INODE_REFRESH_INTERVAL {
            if let Ok(m) = build_inode_map() {
                inode_map = m;
            }
            last_inode_refresh = Instant::now();
        }

        // Cheap: read /proc/net/tcp* and cross-reference cached inode map
        if last_port_refresh.elapsed() >= PORT_REFRESH_INTERVAL && !inode_map.is_empty() {
            if let Ok(m) = build_port_map(&inode_map) {
                port_map = m;
            }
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
    // Exact 5-tuple match first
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

    // UDP fallback: socket may be bound without a connected remote (0.0.0.0:0 / [::]:0)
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
        // Also handle sockets bound to all interfaces (0.0.0.0:port)
        if let wild @ Some(_) =
            port_map.get(&(rec.proto, unspecified, rec.local_port, unspecified, 0))
        {
            return wild;
        }
    }

    None
}

fn build_inode_map() -> procfs::ProcResult<HashMap<u64, (i32, String)>> {
    let mut inode_map: HashMap<u64, (i32, String)> = HashMap::new();

    for proc_res in all_processes()? {
        let process = match proc_res {
            Ok(p) => p,
            Err(_) => continue,
        };
        let stat = match process.stat() {
            Ok(s) => s,
            Err(_) => continue,
        };
        let fds = match process.fd() {
            Ok(f) => f,
            Err(_) => continue,
        };
        for fd in fds.flatten() {
            if let FDTarget::Socket(inode) = fd.target {
                inode_map.insert(inode, (stat.pid, stat.comm.clone()));
            }
        }
    }

    Ok(inode_map)
}

fn build_port_map(
    inode_map: &HashMap<u64, (i32, String)>,
) -> procfs::ProcResult<HashMap<PortKey, (i32, String)>> {
    let mut map = HashMap::new();

    for entry in net::tcp()? {
        if let Some(&(pid, ref comm)) = inode_map.get(&entry.inode) {
            map.insert(
                (
                    Proto::Tcp,
                    entry.local_address.ip(),
                    entry.local_address.port(),
                    entry.remote_address.ip(),
                    entry.remote_address.port(),
                ),
                (pid, comm.clone()),
            );
        }
    }
    for entry in net::tcp6()? {
        if let Some(&(pid, ref comm)) = inode_map.get(&entry.inode) {
            map.insert(
                (
                    Proto::Tcp,
                    entry.local_address.ip(),
                    entry.local_address.port(),
                    entry.remote_address.ip(),
                    entry.remote_address.port(),
                ),
                (pid, comm.clone()),
            );
        }
    }
    for entry in net::udp()? {
        if let Some(&(pid, ref comm)) = inode_map.get(&entry.inode) {
            map.insert(
                (
                    Proto::Udp,
                    entry.local_address.ip(),
                    entry.local_address.port(),
                    entry.remote_address.ip(),
                    entry.remote_address.port(),
                ),
                (pid, comm.clone()),
            );
        }
    }
    for entry in net::udp6()? {
        if let Some(&(pid, ref comm)) = inode_map.get(&entry.inode) {
            map.insert(
                (
                    Proto::Udp,
                    entry.local_address.ip(),
                    entry.local_address.port(),
                    entry.remote_address.ip(),
                    entry.remote_address.port(),
                ),
                (pid, comm.clone()),
            );
        }
    }

    Ok(map)
}

fn capture_on_interface(iface: datalink::NetworkInterface, tx: mpsc::Sender<PacketRecord>) {
    let mut local_v4: Vec<Ipv4Addr> = Vec::new();
    let mut local_v6: Vec<Ipv6Addr> = Vec::new();
    for ipnet in &iface.ips {
        match ipnet.ip() {
            std::net::IpAddr::V4(v4) => local_v4.push(v4),
            std::net::IpAddr::V6(v6) => local_v6.push(v6),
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
