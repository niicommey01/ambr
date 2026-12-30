//! eBPF programs that count TCP/UDP payload bytes per process.
//!
//! An entry probe on each send/receive function remembers the call's socket, and the
//! matching return probe adds the byte count to `TRAFFIC`. Userspace polls that map, so
//! busy connections cost a map update per call rather than an event to deliver.

#![no_std]
#![no_main]

use aya_ebpf::{
    bindings::BPF_NOEXIST,
    helpers::{bpf_get_current_comm, bpf_get_current_pid_tgid, bpf_probe_read_kernel},
    macros::{kprobe, kretprobe, map},
    maps::{LruHashMap, LruPerCpuHashMap},
    programs::{ProbeContext, RetProbeContext},
};

/// Must match `Key` in `src/ebpf.rs`.
#[repr(C)]
pub struct Key {
    pub pid: u32,
    /// Name of the calling thread. Used when the process exits before userspace can
    /// look up its real name.
    pub comm: [u8; 16],
}

/// Must match `Bytes` in `src/ebpf.rs`.
#[repr(C)]
pub struct Bytes {
    pub rx: u64,
    pub tx: u64,
}

/// A send or receive that has been entered but has not returned.
#[repr(C)]
pub struct Call {
    pub sock: u64,
    pub msg: u64,
}

// LRU maps, so entries left by dead processes or missed returns cannot fill them up.
// TRAFFIC is per CPU so that threads of one process can count without atomics.
#[map]
static TRAFFIC: LruPerCpuHashMap<Key, Bytes> = LruPerCpuHashMap::with_max_entries(16384, 0);
#[map]
static CALLS: LruHashMap<u64, Call> = LruHashMap::with_max_entries(16384, 0);

const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;
const MSG_PEEK: u64 = 0x2;
const MSG_ERRQUEUE: u64 = 0x2000;

// Offsets in `struct sock_common`, which starts every `struct sock`. Unchanged for
// many years on kernels built with IPv6 and network namespaces.
const SKC_DADDR: u64 = 0;
const SKC_FAMILY: u64 = 16;
const SKC_V6_DADDR: u64 = 56;

/// tcp_sendmsg, udp_sendmsg, udpv6_sendmsg: (sk, msg, len)
#[kprobe]
pub fn ambr_send(ctx: ProbeContext) -> u32 {
    enter(&ctx);
    0
}

/// tcp_recvmsg, udp_recvmsg, udpv6_recvmsg: (sk, msg, len, flags, ..)
#[kprobe]
pub fn ambr_recv(ctx: ProbeContext) -> u32 {
    // Before Linux 5.19 argument 3 was `nonblock` (0 or 1), which matches neither flag.
    let flags: u64 = ctx.arg(3).unwrap_or(0);
    if flags & (MSG_PEEK | MSG_ERRQUEUE) != 0 {
        // Peeked data is read again later, and the error queue is not traffic.
        let _ = CALLS.remove(&bpf_get_current_pid_tgid());
    } else {
        enter(&ctx);
    }
    0
}

#[kretprobe]
pub fn ambr_send_ret(ctx: RetProbeContext) -> u32 {
    leave(&ctx, true);
    0
}

#[kretprobe]
pub fn ambr_recv_ret(ctx: RetProbeContext) -> u32 {
    leave(&ctx, false);
    0
}

#[inline(always)]
fn enter(ctx: &ProbeContext) {
    let (Some(sock), Some(msg)) = (ctx.arg(0), ctx.arg(1)) else {
        return;
    };
    // udpv6_sendmsg hands IPv4-mapped destinations to udp_sendmsg. The inner call
    // replaces this entry and its return removes it, so the bytes count only once.
    let _ = CALLS.insert(&bpf_get_current_pid_tgid(), &Call { sock, msg }, 0);
}

#[inline(always)]
fn leave(ctx: &RetProbeContext, sent: bool) {
    let id = bpf_get_current_pid_tgid();
    let Some(call) = (unsafe { CALLS.get(&id) }) else {
        return;
    };
    let (sock, msg) = (call.sock, call.msg);
    let _ = CALLS.remove(&id);

    // These functions return `int`. The upper half of the register is undefined, so
    // reading 64 bits would turn errors such as -EAGAIN into about 4 GiB.
    let ret: i32 = ctx.ret().unwrap_or(0);
    if ret <= 0 || is_loopback(sock, msg) {
        return;
    }

    let key = Key {
        pid: (id >> 32) as u32,
        comm: bpf_get_current_comm().unwrap_or_default(),
    };
    let bytes = ret as u64;
    if let Some(total) = TRAFFIC.get_ptr_mut(&key) {
        unsafe {
            if sent {
                (*total).tx += bytes;
            } else {
                (*total).rx += bytes;
            }
        }
    } else {
        let first = if sent {
            Bytes { rx: 0, tx: bytes }
        } else {
            Bytes { rx: bytes, tx: 0 }
        };
        // Without NOEXIST: if another CPU created the entry meanwhile, this still only
        // sets this CPU's slot.
        let _ = TRAFFIC.insert(&key, &first, 0);
    }
}

#[inline(always)]
fn read<T>(addr: u64) -> Option<T> {
    unsafe { bpf_probe_read_kernel(addr as *const T).ok() }
}

/// Whether the peer is on the loopback network. Unconnected UDP sockets have no peer,
/// so for those the address in `msg` is used.
#[inline(always)]
fn is_loopback(sock: u64, msg: u64) -> bool {
    match read::<u16>(sock + SKC_FAMILY) {
        Some(AF_INET) => {
            let peer: [u8; 4] = read(sock + SKC_DADDR).unwrap_or_default();
            if u32::from_ne_bytes(peer) != 0 {
                return peer[0] == 127;
            }
        }
        Some(AF_INET6) => {
            let peer: [u32; 4] = read(sock + SKC_V6_DADDR).unwrap_or_default();
            if peer[0] | peer[1] | peer[2] | peer[3] != 0 {
                return is_loopback_v6(peer);
            }
        }
        _ => return false,
    }

    // msghdr starts with `void *msg_name`, a sockaddr.
    let name: u64 = read(msg).unwrap_or(0);
    if name == 0 {
        return false;
    }
    match read::<u16>(name) {
        Some(AF_INET) => read::<[u8; 4]>(name + 4).unwrap_or_default()[0] == 127,
        Some(AF_INET6) => is_loopback_v6(read(name + 8).unwrap_or_default()),
        _ => false,
    }
}

/// `addr` holds network-order words. Matches ::1 and ::ffff:127.0.0.0/104.
#[inline(always)]
fn is_loopback_v6(addr: [u32; 4]) -> bool {
    if addr[0] | addr[1] != 0 {
        return false;
    }
    (addr[2] == 0 && addr[3] == 1u32.to_be())
        || (addr[2] == 0xffffu32.to_be() && u32::from_be(addr[3]) >> 24 == 127)
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}

#[cfg(not(test))]
#[link_section = "license"]
#[no_mangle]
static LICENSE: [u8; 13] = *b"Dual MIT/GPL\0";
