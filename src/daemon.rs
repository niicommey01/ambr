//! Daemon mode: run recorder + samplers in background and serve snapshots over a Unix socket
//! so the TUI (or other clients) can attach and display data without running as root or
//! holding the DB open.

use crate::{db, live, processes, recorder};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::signal::unix::{signal, SignalKind};

#[derive(Serialize, Deserialize)]
pub struct SnapshotMessage {
    pub processes: Vec<ProcessMessage>,
    pub live_session: (f64, f64, f64),
    pub live_by_interface: Vec<LiveInterfaceMessage>,
}

#[derive(Serialize, Deserialize)]
pub struct ProcessMessage {
    pub pid: i32,
    pub name: String,
    pub rx_mib: f64,
    pub tx_mib: f64,
    pub total_mib: f64,
}

#[derive(Serialize, Deserialize)]
pub struct LiveInterfaceMessage {
    pub interface: String,
    pub rx_mib: f64,
    pub tx_mib: f64,
    pub total_mib: f64,
}

pub fn daemon_socket_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(dirs::data_local_dir)
        .map(|p| p.join("ambr").join("ambr.sock"))
}

pub async fn run_daemon() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let db_path = crate::default_db_path()?;
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(options).await?;
    db::init_db(&pool).await?;

    let pool_rec = pool.clone();
    tokio::spawn(async move {
        let _ = recorder::run_recorder(pool_rec, 10).await;
    });

    let live_state = live::spawn_live_sampler(Duration::from_millis(200));
    // spawn_process_sampler already tries eBPF first and falls back to
    // packet capture internally, so no platform-specific branch is needed here.
    let process_state = processes::spawn_process_sampler(Duration::from_millis(200));

    let pool_pr = pool.clone();
    let process_state_pr = process_state.clone();
    tokio::spawn(async move {
        let _ = crate::process_recorder::run_process_recorder(pool_pr, process_state_pr).await;
    });

    let sock_path = daemon_socket_path().ok_or(
        "could not resolve daemon socket path (set XDG_RUNTIME_DIR or have data_local_dir)",
    )?;
    if sock_path.exists() {
        let _ = std::fs::remove_file(&sock_path);
    }
    if let Some(parent) = sock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let listener = UnixListener::bind(&sock_path)?;
    eprintln!("ambr daemon: listening on {}", sock_path.display());

    let live_state = Arc::new(live_state);
    let process_state = Arc::new(process_state);

    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;
    loop {
        let accepted = tokio::select! {
            r = listener.accept() => r,
            _ = sigterm.recv() => break,
            _ = sigint.recv() => break,
        };
        match accepted {
            Ok((stream, _)) => {
                let live_state = Arc::clone(&live_state);
                let process_state = Arc::clone(&process_state);
                tokio::spawn(async move {
                    let _ = serve_client(stream, live_state, process_state).await;
                });
            }
            Err(e) => eprintln!("ambr daemon: accept error: {}", e),
        }
    }

    // Save what was counted since the last periodic flush.
    crate::process_recorder::flush(&pool, &process_state).await?;
    let _ = std::fs::remove_file(&sock_path);
    Ok(())
}

fn into_snapshot_message(
    live_state: &live::SharedLiveSnapshot,
    process_state: &processes::SharedProcessSnapshot,
) -> SnapshotMessage {
    let (live_session, live_by_interface) = (|| {
        let snap = live_state.lock().ok()?;
        let by_iface: Vec<LiveInterfaceMessage> = snap
            .by_interface
            .iter()
            .map(|s| LiveInterfaceMessage {
                interface: s.interface.clone(),
                rx_mib: s.rx_mib_total,
                tx_mib: s.tx_mib_total,
                total_mib: s.total_mib_total,
            })
            .collect();
        Some((snap.session_total, by_iface))
    })()
    .unwrap_or(((0.0, 0.0, 0.0), vec![]));

    let processes = (|| {
        let snap = process_state.lock().ok()?;
        Some(
            snap.processes
                .iter()
                .map(|p| ProcessMessage {
                    pid: p.pid,
                    name: p.name.clone(),
                    rx_mib: p.rx_mib,
                    tx_mib: p.tx_mib,
                    total_mib: p.total_mib,
                })
                .collect(),
        )
    })()
    .unwrap_or_default();

    SnapshotMessage {
        processes,
        live_session,
        live_by_interface,
    }
}

async fn serve_client(
    mut stream: tokio::net::UnixStream,
    live_state: Arc<live::SharedLiveSnapshot>,
    process_state: Arc<processes::SharedProcessSnapshot>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut interval = tokio::time::interval(Duration::from_millis(200));
    loop {
        interval.tick().await;
        let msg = into_snapshot_message(&live_state, &process_state);
        let json = serde_json::to_string(&msg)?;
        let buf = json.as_bytes();
        let len = buf.len() as u32;
        // write_all returns an error when the client disconnects, which
        // propagates via `?` and ends this per-client task.
        stream.write_all(&len.to_le_bytes()).await?;
        stream.write_all(buf).await?;
    }
}

/// Try to connect to the daemon. If successful, spawns a task that reads snapshots and updates
/// `live_state` and `process_state`, and returns true. Otherwise returns false.
pub async fn try_connect_daemon(
    live_state: live::SharedLiveSnapshot,
    process_state: processes::SharedProcessSnapshot,
) -> bool {
    let path = match daemon_socket_path() {
        Some(p) => p,
        None => return false,
    };
    let stream = match tokio::net::UnixStream::connect(&path).await {
        Ok(s) => s,
        Err(_) => return false,
    };
    tokio::spawn(async move {
        let _ = client_read_loop(stream, live_state, process_state).await;
    });
    true
}

async fn client_read_loop(
    mut stream: tokio::net::UnixStream,
    live_state: live::SharedLiveSnapshot,
    process_state: processes::SharedProcessSnapshot,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut len_buf = [0u8; 4];
    loop {
        stream.read_exact(&mut len_buf).await?;
        let len = u32::from_le_bytes(len_buf) as usize;
        let mut buf = vec![0u8; len];
        stream.read_exact(&mut buf).await?;
        let msg: SnapshotMessage = serde_json::from_slice(&buf)?;
        apply_snapshot(&msg, &live_state, &process_state);
    }
}

fn apply_snapshot(
    msg: &SnapshotMessage,
    live_state: &live::SharedLiveSnapshot,
    process_state: &processes::SharedProcessSnapshot,
) {
    if let Ok(mut guard) = live_state.lock() {
        guard.session_total = msg.live_session;
        guard.by_interface = msg
            .live_by_interface
            .iter()
            .map(|s| live::InterfaceStats {
                interface: s.interface.clone(),
                rx_mib_total: s.rx_mib,
                tx_mib_total: s.tx_mib,
                total_mib_total: s.total_mib,
            })
            .collect();
    }
    if let Ok(mut guard) = process_state.lock() {
        guard.processes = msg
            .processes
            .iter()
            .map(|p| processes::ProcessUsage {
                pid: p.pid,
                name: p.name.clone(),
                // The wire carries MiB only; raw bytes are unused on the client
                // (the client does not run a process recorder).
                rx_bytes: 0,
                tx_bytes: 0,
                rx_mib: p.rx_mib,
                tx_mib: p.tx_mib,
                total_mib: p.total_mib,
            })
            .collect();
    }
}
