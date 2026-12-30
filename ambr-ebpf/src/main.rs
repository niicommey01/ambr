//! eBPF program: kprobes on tcp_sendmsg/tcp_recvmsg and udp_sendmsg/udp_recvmsg
//! to push (pid, bytes, direction) events to a ring buffer for per-process traffic accounting.

#![no_std]
#![no_main]
#![allow(static_mut_refs)]

use aya_ebpf::{
    helpers::bpf_get_current_pid_tgid,
    macros::{kretprobe, map},
    maps::RingBuf,
    programs::RetProbeContext,
};

#[repr(C)]
pub struct TrafficEvent {
    pub pid: u32,
    pub bytes: u32,
    pub is_tx: u8,
    pub _pad: [u8; 3],
}

#[map]
static mut TRAFFIC_EVENTS: RingBuf = RingBuf::with_byte_size(256 * 1024, 0);

#[kretprobe]
pub fn ambr_tcp_sendmsg_ret(ctx: RetProbeContext) -> u32 {
    match try_tcp_sendmsg_ret(ctx) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

#[kretprobe]
pub fn ambr_tcp_recvmsg_ret(ctx: RetProbeContext) -> u32 {
    match try_tcp_recvmsg_ret(ctx) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

#[kretprobe]
pub fn ambr_udp_sendmsg_ret(ctx: RetProbeContext) -> u32 {
    match try_udp_sendmsg_ret(ctx) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

#[kretprobe]
pub fn ambr_udp_recvmsg_ret(ctx: RetProbeContext) -> u32 {
    match try_udp_recvmsg_ret(ctx) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

fn try_tcp_sendmsg_ret(ctx: RetProbeContext) -> Result<(), i64> {
    // Return value is the number of bytes actually sent (or negative error).
    let ret: i64 = ctx.ret().ok_or(1)?;
    if ret <= 0 {
        return Ok(());
    }
    let pid_tgid = bpf_get_current_pid_tgid();
    let pid = (pid_tgid >> 32) as u32; // TGID (process id)
    let ev = TrafficEvent {
        pid,
        bytes: (ret as u64).min(u32::MAX as u64) as u32,
        is_tx: 1,
        _pad: [0; 3],
    };
    let _ = unsafe { TRAFFIC_EVENTS.output(&ev, 0) };
    Ok(())
}

fn try_tcp_recvmsg_ret(ctx: RetProbeContext) -> Result<(), i64> {
    let ret: i64 = ctx.ret().ok_or(1)?;
    if ret <= 0 {
        return Ok(());
    }
    let pid_tgid = bpf_get_current_pid_tgid();
    let pid = (pid_tgid >> 32) as u32; // TGID (process id)
    let ev = TrafficEvent {
        pid,
        bytes: (ret as u64).min(u32::MAX as u64) as u32,
        is_tx: 0,
        _pad: [0; 3],
    };
    let _ = unsafe { TRAFFIC_EVENTS.output(&ev, 0) };
    Ok(())
}

fn try_udp_sendmsg_ret(ctx: RetProbeContext) -> Result<(), i64> {
    // Return value is the number of bytes actually sent (or negative error).
    let ret: i64 = ctx.ret().ok_or(1)?;
    if ret <= 0 {
        return Ok(());
    }
    let pid_tgid = bpf_get_current_pid_tgid();
    let pid = (pid_tgid >> 32) as u32; // TGID (process id)
    let ev = TrafficEvent {
        pid,
        bytes: (ret as u64).min(u32::MAX as u64) as u32,
        is_tx: 1,
        _pad: [0; 3],
    };
    let _ = unsafe { TRAFFIC_EVENTS.output(&ev, 0) };
    Ok(())
}

fn try_udp_recvmsg_ret(ctx: RetProbeContext) -> Result<(), i64> {
    let ret: i64 = ctx.ret().ok_or(1)?;
    if ret <= 0 {
        return Ok(());
    }
    let pid_tgid = bpf_get_current_pid_tgid();
    let pid = (pid_tgid >> 32) as u32; // TGID (process id)
    let ev = TrafficEvent {
        pid,
        bytes: (ret as u64).min(u32::MAX as u64) as u32,
        is_tx: 0,
        _pad: [0; 3],
    };
    let _ = unsafe { TRAFFIC_EVENTS.output(&ev, 0) };
    Ok(())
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
