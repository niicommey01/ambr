use super::capture::{self, port_key, PortMap, Proto, SocketResolver};
use super::{ProcessSnapshot, SharedProcessSnapshot};
#[cfg(feature = "ebpf")]
use crate::ebpf;
use procfs::{
    net,
    process::{all_processes, FDTarget},
};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const INODE_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

pub fn spawn_process_sampler(interval: Duration) -> SharedProcessSnapshot {
    let snapshot: SharedProcessSnapshot = Arc::new(Mutex::new(ProcessSnapshot::default()));

    #[cfg(feature = "ebpf")]
    if let Err(e) = ebpf::spawn_ebpf_process_sampler(Arc::clone(&snapshot)) {
        eprintln!("ambr: eBPF sampler unavailable, falling back to packet capture: {e}");
    } else {
        return snapshot;
    }

    capture::spawn(Arc::clone(&snapshot), interval, ProcfsResolver::default());
    snapshot
}

/// Maps sockets to processes through `/proc/net/*` and `/proc/[pid]/fd`.
#[derive(Default)]
struct ProcfsResolver {
    inodes: HashMap<u64, (i32, String)>,
    /// Socket inodes the last scan could not place (e.g. other users' processes).
    unknown: HashSet<u64>,
    last_scan: Option<Instant>,
}

impl SocketResolver for ProcfsResolver {
    const MIN_INTERVAL: Duration = Duration::from_millis(100);

    fn resolve(&mut self) -> PortMap {
        let sockets = read_sockets();
        // Walking every process's fds is expensive, so only do it on a slow timer
        // or when a socket appears that we have not already failed to place.
        let stale = self
            .last_scan
            .is_none_or(|t| t.elapsed() >= INODE_REFRESH_INTERVAL);
        let is_new = |inode: &u64| {
            *inode != 0 && !self.inodes.contains_key(inode) && !self.unknown.contains(inode)
        };
        if stale || sockets.iter().any(|(_, inode)| is_new(inode)) {
            if let Ok(m) = build_inode_map() {
                self.inodes = m;
            }
            self.unknown = sockets
                .iter()
                .map(|(_, inode)| *inode)
                .filter(|inode| !self.inodes.contains_key(inode))
                .collect();
            self.last_scan = Some(Instant::now());
        }

        sockets
            .into_iter()
            .filter_map(|(key, inode)| Some((key, self.inodes.get(&inode)?.clone())))
            .collect()
    }
}

fn read_sockets() -> Vec<(capture::PortKey, u64)> {
    let mut out = Vec::new();
    for table in [net::tcp(), net::tcp6()].into_iter().flatten() {
        out.extend(table.into_iter().map(|e| {
            (
                port_key(Proto::Tcp, e.local_address, e.remote_address),
                e.inode,
            )
        }));
    }
    for table in [net::udp(), net::udp6()].into_iter().flatten() {
        out.extend(table.into_iter().map(|e| {
            (
                port_key(Proto::Udp, e.local_address, e.remote_address),
                e.inode,
            )
        }));
    }
    out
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
