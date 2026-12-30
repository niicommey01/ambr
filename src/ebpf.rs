//! Linux-only eBPF process traffic sampler (Aya).
//!
//! Loads the `ambr-ebpf` object built by `build.rs` (when feature `ebpf` is enabled) and
//! attaches it to the kernel's TCP/UDP send and receive functions. The kernel side keeps
//! running byte counts per process, and this side polls them.

use aya::maps::{MapData, PerCpuHashMap};
use aya::programs::KProbe;
use aya::{include_bytes_aligned, Ebpf, EbpfLoader, Pod};
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::processes::{add_counts, ByteCounts, PendingBytes};

type Error = Box<dyn std::error::Error + Send + Sync>;

const POLL_INTERVAL: Duration = Duration::from_millis(200);
const PRUNE_INTERVAL: Duration = Duration::from_secs(2);

const SEND_FUNCTIONS: [&str; 3] = ["tcp_sendmsg", "udp_sendmsg", "udpv6_sendmsg"];
const RECV_FUNCTIONS: [&str; 3] = ["tcp_recvmsg", "udp_recvmsg", "udpv6_recvmsg"];

/// Must match `Key` in `ambr-ebpf`.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    pid: u32,
    comm: [u8; 16],
}

/// Must match `Bytes` in `ambr-ebpf`.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Bytes {
    rx: u64,
    tx: u64,
}

// SAFETY: both are `repr(C)` integers with no padding.
unsafe impl Pod for Key {}
unsafe impl Pod for Bytes {}

/// Start the eBPF sampler in a dedicated thread.
///
/// Returns an error if the eBPF object can't be loaded/attached (permissions, missing kernel symbols, etc).
pub fn spawn_ebpf_process_sampler(pending: PendingBytes) -> Result<(), Error> {
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();

    std::thread::spawn(move || {
        let mut bpf = match load() {
            Ok(bpf) => bpf,
            Err(e) => {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }
        };
        let map = bpf
            .map_mut("TRAFFIC")
            .ok_or_else(|| "missing TRAFFIC map".to_string())
            .and_then(|m| PerCpuHashMap::try_from(m).map_err(|e| e.to_string()));
        match map {
            Ok(map) => {
                // If the caller stopped waiting it has fallen back to packet capture,
                // and running both would count everything twice.
                if ready_tx.send(Ok(())).is_ok() {
                    // Loading briefly needs a few MB. Return it, since this may run for months.
                    #[cfg(target_env = "gnu")]
                    // SAFETY: malloc_trim only releases memory the allocator has free.
                    unsafe {
                        libc::malloc_trim(0);
                    }
                    poll(map, pending);
                }
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
            }
        }
    });

    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(result) => result.map_err(Into::into),
        Err(_) => Err("eBPF sampler init timed out".into()),
    }
}

fn load() -> Result<Ebpf, Error> {
    // By default the loader parses the type information of the whole kernel, which takes
    // about 20 MB and is only needed by programs that adapt to struct layouts.
    let mut bpf = EbpfLoader::new()
        .btf(None)
        .load(include_bytes_aligned!(concat!(env!("OUT_DIR"), "/ambr")))
        .map_err(|e| format!("failed to load eBPF object: {e}"))?;
    // Return probes go first: a return without a recorded entry is ignored.
    attach(&mut bpf, "ambr_send_ret", &SEND_FUNCTIONS)?;
    attach(&mut bpf, "ambr_recv_ret", &RECV_FUNCTIONS)?;
    attach(&mut bpf, "ambr_send", &SEND_FUNCTIONS)?;
    attach(&mut bpf, "ambr_recv", &RECV_FUNCTIONS)?;
    Ok(bpf)
}

fn attach(bpf: &mut Ebpf, name: &str, functions: &[&str]) -> Result<(), Error> {
    let program: &mut KProbe = bpf
        .program_mut(name)
        .ok_or_else(|| format!("missing eBPF program {name}"))?
        .try_into()?;
    program
        .load()
        .map_err(|e| format!("failed to load {name}: {e}"))?;
    for function in functions {
        if let Err(e) = program.attach(function, 0) {
            // The IPv6 functions are absent when IPv6 is disabled or not loaded.
            if function.starts_with("udpv6_") {
                continue;
            }
            return Err(format!("failed to attach {name} to {function}: {e}").into());
        }
    }
    Ok(())
}

fn poll(mut map: PerCpuHashMap<&mut MapData, Key, Bytes>, pending: PendingBytes) {
    let mut counts = Counts::default();
    let mut last_prune = Instant::now();
    loop {
        // An entry removed mid-iteration yields an error; the rest are still valid.
        let entries: Vec<(Key, Bytes)> = map
            .iter()
            .filter_map(Result::ok)
            .map(|(key, per_cpu)| {
                let sum = per_cpu.iter().fold(Bytes::default(), |acc, b| Bytes {
                    rx: acc.rx + b.rx,
                    tx: acc.tx + b.tx,
                });
                (key, sum)
            })
            .collect();
        let new = counts.update(entries, process_name);

        if last_prune.elapsed() >= PRUNE_INTERVAL {
            for key in counts.prune(|pid| process_name(pid).is_some()) {
                let _ = map.remove(&key);
            }
            last_prune = Instant::now();
        }

        if !new.is_empty() {
            if let Ok(mut guard) = pending.lock() {
                add_counts(&mut guard, new);
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn process_name(pid: u32) -> Option<String> {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

struct Seen {
    bytes: Bytes,
    name: String,
    /// Unchanged since the previous prune.
    idle: bool,
}

#[derive(Default)]
struct Counts {
    seen: HashMap<Key, Seen>,
}

impl Counts {
    /// Take the kernel's running counts and return what is new, by process name.
    fn update(
        &mut self,
        entries: Vec<(Key, Bytes)>,
        process_name: impl Fn(u32) -> Option<String>,
    ) -> ByteCounts {
        let mut new = ByteCounts::new();
        for (key, now) in entries {
            let before = self.seen.get(&key).map(|s| s.bytes).unwrap_or_default();
            if now == before {
                continue;
            }
            let (rx, tx) = if now.rx < before.rx || now.tx < before.tx {
                // The kernel evicted this entry and started it again from zero.
                (now.rx, now.tx)
            } else {
                (now.rx - before.rx, now.tx - before.tx)
            };

            // After exit, use the name from earlier polls, or else the thread's.
            let name = process_name(key.pid)
                .or_else(|| self.seen.get(&key).map(|s| s.name.clone()))
                .unwrap_or_else(|| comm_to_string(&key.comm));

            let entry = new.entry(name.clone()).or_default();
            entry.0 += rx;
            entry.1 += tx;
            let seen = Seen {
                bytes: now,
                name,
                idle: false,
            };
            self.seen.insert(key, seen);
        }
        new
    }

    /// Forget exited processes, returning the kernel entries to delete. Entries must
    /// first go a whole interval without changing, so no final bytes are lost.
    fn prune(&mut self, is_alive: impl Fn(u32) -> bool) -> Vec<Key> {
        let mut dead = Vec::new();
        self.seen.retain(|key, seen| {
            let remove = seen.idle && !is_alive(key.pid);
            seen.idle = true;
            if remove {
                dead.push(*key);
            }
            !remove
        });
        dead
    }
}

fn comm_to_string(comm: &[u8; 16]) -> String {
    let len = comm.iter().position(|&b| b == 0).unwrap_or(comm.len());
    String::from_utf8_lossy(&comm[..len]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(pid: u32, name: &str) -> Key {
        let mut comm = [0; 16];
        comm[..name.len()].copy_from_slice(name.as_bytes());
        Key { pid, comm }
    }

    fn b(rx: u64, tx: u64) -> Bytes {
        Bytes { rx, tx }
    }

    #[test]
    fn counts_only_what_is_new() {
        let mut c = Counts::default();
        let k = key(1, "worker");
        let alive = |_| Some("app".to_string());
        assert_eq!(c.update(vec![(k, b(100, 5))], alive)["app"], (100, 5));
        assert_eq!(c.update(vec![(k, b(150, 5))], alive)["app"], (50, 0));
        assert!(c.update(vec![(k, b(150, 5))], alive).is_empty());
        // Evicted and restarted by the kernel.
        assert_eq!(c.update(vec![(k, b(10, 1))], alive)["app"], (10, 1));
    }

    #[test]
    fn exited_processes_are_still_counted() {
        let mut c = Counts::default();
        // Never seen alive: falls back to the thread name.
        assert_eq!(
            c.update(vec![(key(1, "curl"), b(9, 1))], |_| None)["curl"],
            (9, 1)
        );
        // Seen alive earlier: keeps the process name.
        let k = key(2, "worker");
        c.update(vec![(k, b(5, 0))], |_| Some("app".into()));
        assert_eq!(c.update(vec![(k, b(8, 0))], |_| None)["app"], (3, 0));

        assert!(c.prune(|_| false).is_empty()); // changed since the last prune
        assert_eq!(c.prune(|_| false).len(), 2);
        assert!(c.seen.is_empty());
    }
}
