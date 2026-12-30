//! Per-process accounting from captured packets, shared by all platforms.
//!
//! Packets are matched to processes by address and port. How sockets map to processes
//! is platform-specific and supplied by a [`SocketResolver`].

use super::{ByteCounts, ProcessUsage, SharedProcessSnapshot, MIB, UNATTRIBUTED};
use pnet::datalink::{self, Channel, Config};
use pnet::packet::{
    ethernet::{EtherTypes, EthernetPacket},
    ip::{IpNextHeaderProtocol, IpNextHeaderProtocols},
    ipv4::Ipv4Packet,
    ipv6::Ipv6Packet,
    tcp::TcpPacket,
    udp::UdpPacket,
    Packet,
};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, RwLock,
    },
    thread,
    time::{Duration, Instant},
};

/// How often to refresh the port map while every flow already has a known owner.
const PORT_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const INTERFACE_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
/// How long to keep looking for a flow's owner before giving up on it.
const UNRESOLVED_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounds memory if something (e.g. a port scan) creates endless unowned flows.
const MAX_UNRESOLVED_FLOWS: usize = 4096;
const MAX_IDLE_PIDS: usize = 1024;

const ANY_V4: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
const ANY_V6: IpAddr = IpAddr::V6(Ipv6Addr::UNSPECIFIED);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum Proto {
    Tcp,
    Udp,
}

/// Protocol, local address and port, remote address and port.
pub(super) type PortKey = (Proto, IpAddr, u16, IpAddr, u16);
pub(super) type PortMap = HashMap<PortKey, (i32, String)>;

pub(super) trait SocketResolver: Send + 'static {
    /// Shortest time to leave between calls to [`resolve`](Self::resolve). Processes
    /// that open and close a connection faster than this end up unattributed.
    const MIN_INTERVAL: Duration;

    /// List the current sockets and the process that owns each.
    fn resolve(&mut self) -> PortMap;
}

/// Build a key as packets will see it: a dual-stack socket carrying IPv4 traffic is
/// listed as `::ffff:a.b.c.d`, but its packets are plain IPv4.
pub(super) fn port_key(proto: Proto, local: SocketAddr, remote: SocketAddr) -> PortKey {
    (
        proto,
        local.ip().to_canonical(),
        local.port(),
        remote.ip().to_canonical(),
        remote.port(),
    )
}

struct PacketRecord {
    key: PortKey,
    outgoing: bool,
    bytes: u64,
}

struct Unresolved {
    rx: u64,
    tx: u64,
    since: Instant,
}

pub(super) fn spawn(
    snapshot: SharedProcessSnapshot,
    interval: Duration,
    resolver: impl SocketResolver,
) {
    let (tx, rx) = mpsc::channel::<PacketRecord>();
    thread::spawn(move || run_aggregator(rx, snapshot, interval, resolver));
    thread::spawn(move || watch_interfaces(tx));
}

#[derive(Default)]
struct Attributor {
    port_map: PortMap,
    totals: HashMap<i32, (u64, u64, String)>,
    unresolved: HashMap<PortKey, Unresolved>,
    /// Whether a flow was added to `unresolved` since the last refresh.
    new_unresolved: bool,
    /// Counts not yet handed to the shared snapshot.
    pending: ByteCounts,
}

impl Attributor {
    fn record(&mut self, rec: PacketRecord, now: Instant) {
        let (rx, tx) = if rec.outgoing {
            (0, rec.bytes)
        } else {
            (rec.bytes, 0)
        };
        if let Some((pid, name)) = lookup(&self.port_map, &rec.key).cloned() {
            self.credit(pid, name, rx, tx);
        } else if self.unresolved.len() < MAX_UNRESOLVED_FLOWS
            || self.unresolved.contains_key(&rec.key)
        {
            // Usually a connection newer than the port map: retry after a refresh.
            let flow = self.unresolved.entry(rec.key).or_insert_with(|| {
                self.new_unresolved = true;
                Unresolved {
                    rx: 0,
                    tx: 0,
                    since: now,
                }
            });
            flow.rx += rx;
            flow.tx += tx;
        } else {
            self.add_pending(UNATTRIBUTED.to_string(), rx, tx);
        }
    }

    fn update_ports(&mut self, port_map: PortMap, now: Instant) {
        self.port_map = port_map;
        self.new_unresolved = false;
        for (key, flow) in std::mem::take(&mut self.unresolved) {
            if let Some((pid, name)) = lookup(&self.port_map, &key).cloned() {
                self.credit(pid, name, flow.rx, flow.tx);
            } else if now.duration_since(flow.since) >= UNRESOLVED_TIMEOUT {
                self.add_pending(UNATTRIBUTED.to_string(), flow.rx, flow.tx);
            } else {
                self.unresolved.insert(key, flow);
            }
        }
        if self.totals.len() > MAX_IDLE_PIDS {
            let live: std::collections::HashSet<i32> =
                self.port_map.values().map(|(pid, _)| *pid).collect();
            self.totals.retain(|pid, _| live.contains(pid));
        }
    }

    fn credit(&mut self, pid: i32, name: String, rx: u64, tx: u64) {
        let entry = self.totals.entry(pid).or_insert((0, 0, name.clone()));
        if entry.2 != name {
            // The PID now belongs to a different program.
            *entry = (0, 0, name.clone());
        }
        entry.0 += rx;
        entry.1 += tx;
        self.add_pending(name, rx, tx);
    }

    fn add_pending(&mut self, name: String, rx: u64, tx: u64) {
        let entry = self.pending.entry(name).or_default();
        entry.0 += rx;
        entry.1 += tx;
    }

    fn publish(&mut self, snapshot: &SharedProcessSnapshot) {
        let mut processes: Vec<ProcessUsage> = self
            .totals
            .iter()
            .map(|(pid, (rx, tx, name))| {
                let rx_mib = *rx as f64 / MIB;
                let tx_mib = *tx as f64 / MIB;
                ProcessUsage {
                    pid: *pid,
                    name: name.clone(),
                    rx_bytes: *rx,
                    tx_bytes: *tx,
                    rx_mib,
                    tx_mib,
                    total_mib: rx_mib + tx_mib,
                }
            })
            .collect();
        processes.sort_by(|a, b| b.total_mib.total_cmp(&a.total_mib));

        if let Ok(mut guard) = snapshot.lock() {
            guard.processes = processes;
            guard.add_pending(std::mem::take(&mut self.pending));
        }
    }
}

fn run_aggregator<R: SocketResolver>(
    rx: mpsc::Receiver<PacketRecord>,
    snapshot: SharedProcessSnapshot,
    snapshot_interval: Duration,
    mut resolver: R,
) {
    let mut state = Attributor::default();
    state.update_ports(resolver.resolve(), Instant::now());
    let mut last_refresh = Instant::now();
    let mut last_snapshot = Instant::now();
    let mut traffic_since_refresh = false;

    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(rec) => {
                traffic_since_refresh = true;
                state.record(rec, Instant::now());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        // Look up a new flow's owner quickly, before a short-lived process can exit.
        // Otherwise refresh slowly, and not at all while idle: resolving can mean
        // running a subprocess.
        let refresh_after = if state.new_unresolved {
            R::MIN_INTERVAL
        } else {
            PORT_REFRESH_INTERVAL.max(R::MIN_INTERVAL)
        };
        if (traffic_since_refresh || !state.unresolved.is_empty())
            && last_refresh.elapsed() >= refresh_after
        {
            state.update_ports(resolver.resolve(), Instant::now());
            last_refresh = Instant::now();
            traffic_since_refresh = false;
        }

        if last_snapshot.elapsed() >= snapshot_interval {
            state.publish(&snapshot);
            last_snapshot = Instant::now();
        }
    }
}

fn lookup<'a>(port_map: &'a PortMap, key: &PortKey) -> Option<&'a (i32, String)> {
    if let Some(owner) = port_map.get(key) {
        return Some(owner);
    }
    let &(proto, local_ip, local_port, _, _) = key;
    if proto != Proto::Udp {
        return None;
    }
    // A UDP socket may have no fixed remote, and may be bound to all addresses.
    // An IPv6 wildcard socket also receives IPv4.
    [local_ip, ANY_V4, ANY_V6].into_iter().find_map(|local| {
        [ANY_V4, ANY_V6]
            .into_iter()
            .find_map(|remote| port_map.get(&(proto, local, local_port, remote, 0)))
    })
}

struct Capture {
    ips: RwLock<Vec<IpAddr>>,
    alive: AtomicBool,
}

/// Keep one capture thread per usable interface, following interfaces that appear,
/// disappear or change address (new Wi-Fi network, VPN, resume from sleep).
fn watch_interfaces(tx: mpsc::Sender<PacketRecord>) {
    let mut active: HashMap<(String, u32), Arc<Capture>> = HashMap::new();
    loop {
        active.retain(|_, c| c.alive.load(Ordering::Relaxed));
        for iface in datalink::interfaces() {
            if !iface.is_up() || iface.is_loopback() || iface.ips.is_empty() {
                continue;
            }
            let ips: Vec<IpAddr> = iface.ips.iter().map(|n| n.ip()).collect();
            let id = (iface.name.clone(), iface.index);
            if let Some(capture) = active.get(&id) {
                if let Ok(mut guard) = capture.ips.write() {
                    *guard = ips;
                }
                continue;
            }
            let capture = Arc::new(Capture {
                ips: RwLock::new(ips),
                alive: AtomicBool::new(true),
            });
            active.insert(id, Arc::clone(&capture));
            let tx = tx.clone();
            thread::spawn(move || {
                capture_on_interface(&iface, &capture, &tx);
                capture.alive.store(false, Ordering::Relaxed);
            });
        }
        thread::sleep(INTERFACE_REFRESH_INTERVAL);
    }
}

/// Open the capture socket with a larger receive buffer than the default, which holds
/// only a few merged 64 KiB frames and so drops packets during fast transfers.
#[cfg(target_os = "linux")]
fn open_socket() -> Option<i32> {
    let receive_buffer: libc::c_int = 16 * 1024 * 1024;
    // SAFETY: plain system calls; the option pointer and length describe a live c_int.
    unsafe {
        // Protocol 0 receives nothing until pnet binds the socket to one interface.
        let fd = libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return None;
        }
        // FORCE may exceed the system limit but needs CAP_NET_ADMIN.
        for option in [libc::SO_RCVBUFFORCE, libc::SO_RCVBUF] {
            let result = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                option,
                (&raw const receive_buffer).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            if result == 0 {
                break;
            }
        }
        Some(fd)
    }
}

fn capture_on_interface(
    iface: &datalink::NetworkInterface,
    capture: &Capture,
    tx: &mpsc::Sender<PacketRecord>,
) {
    let config = Config {
        read_timeout: Some(Duration::from_millis(200)),
        // Only this machine's own traffic is counted.
        promiscuous: false,
        #[cfg(target_os = "linux")]
        socket_fd: match open_socket() {
            Some(fd) => Some(fd),
            None => return,
        },
        ..Config::default()
    };
    let mut rx = match datalink::channel(iface, config) {
        Ok(Channel::Ethernet(_, rx)) => rx,
        _ => return,
    };

    loop {
        match rx.next() {
            Ok(frame) => {
                let rec = match capture.ips.read() {
                    Ok(ips) => parse_packet(frame, &ips),
                    Err(_) => return,
                };
                if let Some(rec) = rec {
                    if tx.send(rec).is_err() {
                        return;
                    }
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
    }
}

fn parse_packet(frame: &[u8], local_ips: &[IpAddr]) -> Option<PacketRecord> {
    let eth = EthernetPacket::new(frame)?;
    match eth.get_ethertype() {
        EtherTypes::Ipv4 => {
            let ip = Ipv4Packet::new(eth.payload())?;
            parse_transport(
                ip.get_source().into(),
                ip.get_destination().into(),
                ip.get_next_level_protocol(),
                ip.payload(),
                usize::from(ip.get_total_length())
                    .saturating_sub(usize::from(ip.get_header_length()) * 4),
                local_ips,
            )
        }
        EtherTypes::Ipv6 => {
            let ip = Ipv6Packet::new(eth.payload())?;
            parse_transport(
                ip.get_source().into(),
                ip.get_destination().into(),
                ip.get_next_header(),
                ip.payload(),
                usize::from(ip.get_payload_length()),
                local_ips,
            )
        }
        _ => None,
    }
}

fn parse_transport(
    src: IpAddr,
    dst: IpAddr,
    protocol: IpNextHeaderProtocol,
    payload: &[u8],
    length: usize,
    local_ips: &[IpAddr],
) -> Option<PacketRecord> {
    let (proto, sport, dport) = match protocol {
        IpNextHeaderProtocols::Tcp => {
            let p = TcpPacket::new(payload)?;
            (Proto::Tcp, p.get_source(), p.get_destination())
        }
        IpNextHeaderProtocols::Udp => {
            let p = UdpPacket::new(payload)?;
            (Proto::Udp, p.get_source(), p.get_destination())
        }
        _ => return None,
    };
    let outgoing = local_ips.contains(&src);
    let key = if outgoing {
        (proto, src, sport, dst, dport)
    } else if local_ips.contains(&dst) {
        (proto, dst, dport, src, sport)
    } else {
        return None;
    };
    Some(PacketRecord {
        key,
        outgoing,
        // Use the length from the IP header: the kernel can merge packets into frames of
        // up to 64 KiB, and `payload` stops at the end of the read buffer. Frames beyond
        // 64 KiB have a zero length field.
        bytes: length.max(payload.len()) as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(proto: Proto, local: &str, remote: &str) -> PortKey {
        port_key(proto, local.parse().unwrap(), remote.parse().unwrap())
    }

    fn packet(key: PortKey, outgoing: bool, bytes: u64) -> PacketRecord {
        PacketRecord {
            key,
            outgoing,
            bytes,
        }
    }

    #[test]
    fn dual_stack_sockets_match_ipv4_packets() {
        let mut map = PortMap::new();
        map.insert(
            key(Proto::Tcp, "[::ffff:10.0.0.2]:5000", "[::ffff:1.1.1.1]:443"),
            (1, "node".into()),
        );
        map.insert(
            key(Proto::Udp, "[::]:6000", "[::]:0"),
            (2, "firefox".into()),
        );
        let tcp = key(Proto::Tcp, "10.0.0.2:5000", "1.1.1.1:443");
        let udp = key(Proto::Udp, "10.0.0.2:6000", "1.1.1.1:443");
        assert_eq!(lookup(&map, &tcp).unwrap().0, 1);
        assert_eq!(lookup(&map, &udp).unwrap().0, 2);
        // TCP must match exactly: no wildcard fallback.
        let other = key(Proto::Tcp, "10.0.0.2:6000", "1.1.1.1:443");
        assert!(lookup(&map, &other).is_none());
    }

    #[test]
    fn length_comes_from_the_header_when_the_frame_is_cut_short() {
        use pnet::packet::{ethernet::MutableEthernetPacket, ipv4::MutableIpv4Packet};
        let mut frame = [0u8; 14 + 20 + 100];
        let mut ip = MutableIpv4Packet::new(&mut frame[14..]).unwrap();
        ip.set_version(4);
        ip.set_header_length(5);
        ip.set_total_length(60_000);
        ip.set_next_level_protocol(IpNextHeaderProtocols::Tcp);
        ip.set_destination(Ipv4Addr::new(10, 0, 0, 2));
        MutableEthernetPacket::new(&mut frame)
            .unwrap()
            .set_ethertype(EtherTypes::Ipv4);
        let rec = parse_packet(&frame, &["10.0.0.2".parse().unwrap()]).unwrap();
        assert!(!rec.outgoing);
        assert_eq!(rec.bytes, 60_000 - 20);
    }

    #[test]
    fn early_packets_are_credited_once_the_owner_is_known() {
        let mut a = Attributor::default();
        let now = Instant::now();
        let k = key(Proto::Tcp, "10.0.0.2:5000", "1.1.1.1:443");
        a.record(packet(k, true, 100), now);
        a.record(packet(k, false, 900), now);
        assert!(a.pending.is_empty());
        a.update_ports([(k, (7, "curl".to_string()))].into(), now);
        assert_eq!(a.pending["curl"], (900, 100));
        assert_eq!(a.totals[&7], (900, 100, "curl".to_string()));
        assert!(a.unresolved.is_empty());
    }

    #[test]
    fn unowned_packets_are_reported_not_dropped() {
        let mut a = Attributor::default();
        let now = Instant::now();
        let k = key(Proto::Tcp, "10.0.0.2:5000", "1.1.1.1:443");
        a.record(packet(k, false, 500), now);
        a.update_ports(PortMap::new(), now);
        assert!(a.pending.is_empty());
        a.update_ports(PortMap::new(), now + UNRESOLVED_TIMEOUT);
        assert_eq!(a.pending[UNATTRIBUTED], (500, 0));
    }

    #[test]
    fn pid_reuse_starts_a_new_total() {
        let mut a = Attributor::default();
        a.credit(1, "a".into(), 1000, 0);
        a.credit(1, "b".into(), 10, 0);
        assert_eq!(a.totals[&1], (10, 0, "b".to_string()));
        assert_eq!(a.pending["a"], (1000, 0));
        assert_eq!(a.pending["b"], (10, 0));
    }
}
