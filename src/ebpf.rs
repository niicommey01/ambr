//! Linux-only eBPF process traffic sampler (Aya).
//!
//! Loads the `ambr-ebpf` object built by `build.rs` (when feature `ebpf` is enabled),
//! attaches kprobes/kretprobes for TCP/UDP send/recv, reads events from a ring buffer,
//! and maintains a `ProcessSnapshot` in memory.

use aya::maps::RingBuf;
use aya::programs::KProbe;
use aya::{include_bytes_aligned, Ebpf};
use std::collections::HashMap;
use std::fs;
use std::mem;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::processes::{ProcessSnapshot, ProcessUsage, SharedProcessSnapshot};

const MIB: f64 = 1024.0 * 1024.0;

#[repr(C)]
#[derive(Clone, Copy)]
struct TrafficEvent {
    pid: u32,
    bytes: u32,
    is_tx: u8,
    _pad: [u8; 3],
}

/// Start the eBPF sampler in a dedicated thread.
///
/// Returns an error if the eBPF object can't be loaded/attached (permissions, missing kernel symbols, etc).
pub fn spawn_ebpf_process_sampler(
    snapshot: SharedProcessSnapshot,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // A tiny, atomic “keep running” flag so we can stop later if needed.
    // For now, this just lives for the lifetime of the process.
    let running = Arc::new(AtomicBool::new(true));
    let running_thread = Arc::clone(&running);

    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();

    std::thread::spawn(move || {
        let _ = run(snapshot, running_thread, ready_tx);
    });

    match ready_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(msg)) => Err(msg.into()),
        Err(_) => Err("eBPF sampler init timed out".into()),
    }
}

fn run(
    snapshot: SharedProcessSnapshot,
    running: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(), String>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut bpf = match Ebpf::load(include_bytes_aligned!(concat!(env!("OUT_DIR"), "/ambr"))) {
        Ok(bpf) => bpf,
        Err(e) => {
            let _ = ready.send(Err(format!("failed to load eBPF object: {e}")));
            return Err(Box::new(e));
        }
    };

    // Attach probes. All four are kretprobes (kind is encoded in the ELF section),
    // but the userspace handle type is still `KProbe` in Aya.
    if let Err(e) = attach_kprobe(bpf.program_mut("ambr_tcp_sendmsg_ret"), "tcp_sendmsg") {
        let _ = ready.send(Err(format!("failed to attach tcp_sendmsg kretprobe: {e}")));
        return Err(e);
    }
    if let Err(e) = attach_kprobe(bpf.program_mut("ambr_tcp_recvmsg_ret"), "tcp_recvmsg") {
        let _ = ready.send(Err(format!("failed to attach tcp_recvmsg kretprobe: {e}")));
        return Err(e);
    }
    if let Err(e) = attach_kprobe(bpf.program_mut("ambr_udp_sendmsg_ret"), "udp_sendmsg") {
        let _ = ready.send(Err(format!("failed to attach udp_sendmsg kretprobe: {e}")));
        return Err(e);
    }
    if let Err(e) = attach_kprobe(bpf.program_mut("ambr_udp_recvmsg_ret"), "udp_recvmsg") {
        let _ = ready.send(Err(format!("failed to attach udp_recvmsg kretprobe: {e}")));
        return Err(e);
    }

    let ring_map = match bpf.map_mut("TRAFFIC_EVENTS") {
        Some(m) => m,
        None => {
            let _ = ready.send(Err("missing TRAFFIC_EVENTS map".to_string()));
            return Err("missing TRAFFIC_EVENTS map".into());
        }
    };
    let mut ring = match RingBuf::try_from(ring_map) {
        Ok(r) => r,
        Err(e) => {
            let _ = ready.send(Err(format!("failed to open ringbuf: {e}")));
            return Err(Box::new(e));
        }
    };

    let _ = ready.send(Ok(()));

    let mut totals: HashMap<u32, (u64, u64)> = HashMap::new(); // pid -> (rx_bytes, tx_bytes)
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut last_name_refresh = Instant::now();
    let mut last_snapshot = Instant::now();

    // When the ringbuf FD is readable, `next()` yields events. We'll poll in a tight loop and
    // use small sleeps to avoid busy-spinning when idle.
    while running.load(Ordering::Relaxed) {
        let mut got_any = false;
        while let Some(item) = ring.next() {
            got_any = true;
            if item.len() < mem::size_of::<TrafficEvent>() {
                continue;
            }
            let ev = unsafe { read_event(&item) };
            let entry = totals.entry(ev.pid).or_insert((0, 0));
            if ev.is_tx != 0 {
                entry.1 = entry.1.saturating_add(ev.bytes as u64);
            } else {
                entry.0 = entry.0.saturating_add(ev.bytes as u64);
            }
        }

        // Refresh PID->name occasionally (and also when we see new PIDs).
        // This also prunes dead PIDs and detects PID reuse.
        if last_name_refresh.elapsed() >= Duration::from_secs(2) {
            refresh_names(&mut totals, &mut names);
            last_name_refresh = Instant::now();
        }

        // Push snapshot at ~200ms to match the rest of the app.
        if last_snapshot.elapsed() >= Duration::from_millis(200) {
            if names.len() < totals.len() {
                refresh_names(&mut totals, &mut names);
            }
            write_snapshot(&snapshot, &totals, &names);
            last_snapshot = Instant::now();
        }

        if !got_any {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    Ok(())
}

unsafe fn read_event(bytes: &[u8]) -> TrafficEvent {
    // RingBuf entries are 8-byte aligned, but use read_unaligned to be safe.
    std::ptr::read_unaligned(bytes.as_ptr() as *const TrafficEvent)
}

fn attach_kprobe(
    program: Option<&mut aya::programs::Program>,
    attach_to: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let program = program.ok_or("missing eBPF program")?;
    let program: &mut KProbe = program.try_into()?;
    program.load()?;
    program.attach(attach_to, 0)?;
    Ok(())
}

fn refresh_names(totals: &mut HashMap<u32, (u64, u64)>, names: &mut HashMap<u32, String>) {
    let pids: Vec<u32> = totals.keys().copied().collect();
    for pid in pids {
        let path = format!("/proc/{pid}/comm");
        match fs::read_to_string(&path) {
            Ok(s) => {
                let name = s.trim().to_string();
                if name.is_empty() {
                    continue;
                }
                // Detect PID reuse: if the comm changed, the PID was reassigned
                // to a different process, so reset its accumulated totals.
                if let Some(prev) = names.get(&pid) {
                    if *prev != name {
                        if let Some(t) = totals.get_mut(&pid) {
                            *t = (0, 0);
                        }
                    }
                }
                names.insert(pid, name);
            }
            Err(_) => {
                // Dead PID: prune its entry to bound memory over long runs.
                totals.remove(&pid);
                names.remove(&pid);
            }
        }
    }
}

fn write_snapshot(
    snapshot: &SharedProcessSnapshot,
    totals: &HashMap<u32, (u64, u64)>,
    names: &HashMap<u32, String>,
) {
    let mut processes: Vec<ProcessUsage> = Vec::with_capacity(totals.len());
    for (pid_u32, (rx_b, tx_b)) in totals.iter() {
        let pid = *pid_u32 as i32;
        let name = names
            .get(pid_u32)
            .cloned()
            .unwrap_or_else(|| pid.to_string());
        let rx_mib = *rx_b as f64 / MIB;
        let tx_mib = *tx_b as f64 / MIB;
        processes.push(ProcessUsage {
            pid,
            name,
            rx_bytes: *rx_b,
            tx_bytes: *tx_b,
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
        *guard = ProcessSnapshot { processes };
    }
}
