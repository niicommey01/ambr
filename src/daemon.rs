//! The background daemon, and the client the TUI uses to talk to it.
//!
//! The daemon records traffic and owns the database. Run as root it serves the whole
//! machine from `/run/ambr/ambr.sock`; otherwise it serves only the user running it.
//!
//! Each message is a little-endian `u32` length followed by that much JSON. The client
//! sends a [`Request`] and gets one [`Response`] back.

use crate::{db, process_recorder, processes, recorder};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{signal, SignalKind};

type Error = Box<dyn std::error::Error + Send + Sync>;

const SYSTEM_SOCKET: &str = "/var/run/ambr/ambr.sock";
const MAX_REQUEST: usize = 4 * 1024;
const MAX_RESPONSE: usize = 16 * 1024 * 1024;
const CLIENT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum Request {
    History,
    /// Per-process totals over the last `hours` hours.
    Processes {
        hours: u32,
    },
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum Response {
    History(db::History),
    Processes(Vec<db::ProcessPeriodRow>),
    /// This user may not read the daemon's data.
    Denied,
    Error(String),
}

fn user_socket_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(dirs::data_local_dir)
        .map(|p| p.join("ambr").join("ambr.sock"))
}

// ---- Server ----

struct Server {
    pool: sqlx::SqlitePool,
    pending: processes::PendingBytes,
    /// Users, besides root and the daemon's own, who may read the data.
    allowed_uids: Vec<u32>,
}

/// Record traffic and answer clients until told to stop.
pub async fn run_daemon(allowed_uids: Vec<u32>) -> Result<(), Error> {
    let socket = if crate::is_root() {
        PathBuf::from(SYSTEM_SOCKET)
    } else {
        user_socket_path().ok_or("could not find a directory for the daemon socket")?
    };
    // Bind before recording: two daemons would count everything twice.
    let listener = bind(&socket)?;

    let pool = db::open(&crate::default_db_path()?).await?;
    let pool_rec = pool.clone();
    tokio::spawn(async move {
        let _ = recorder::run_recorder(pool_rec, 10).await;
    });
    let pending = processes::spawn_process_sampler(Duration::from_millis(200));
    let (pool_pr, pending_pr) = (pool.clone(), pending.clone());
    tokio::spawn(async move {
        let _ = process_recorder::run_process_recorder(pool_pr, pending_pr).await;
    });
    eprintln!("ambr daemon: listening on {}", socket.display());

    let server = Arc::new(Server {
        pool,
        pending,
        allowed_uids,
    });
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
                let server = Arc::clone(&server);
                tokio::spawn(async move {
                    let allowed = stream
                        .peer_cred()
                        .is_ok_and(|peer| server.may_read(peer.uid()));
                    // An error here only means that this client went away.
                    let _ = server.serve(stream, allowed).await;
                });
            }
            Err(e) => {
                eprintln!("ambr daemon: accept error: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }

    // Save what was counted since the last periodic flush.
    process_recorder::flush(&server.pool, &server.pending).await?;
    let _ = std::fs::remove_file(&socket);
    Ok(())
}

fn bind(path: &Path) -> Result<UnixListener, Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if StdUnixStream::connect(path).is_ok() {
        return Err(format!("already running (listening on {})", path.display()).into());
    }
    // Nothing answered, so any socket file is left over from a crash.
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let listener = UnixListener::bind(path)
        .map_err(|e| format!("cannot listen on {}: {e}", path.display()))?;
    // Anyone may connect; `run_daemon` checks who they are.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    Ok(listener)
}

impl Server {
    async fn serve(&self, mut stream: UnixStream, allowed: bool) -> io::Result<()> {
        loop {
            let len = stream.read_u32_le().await? as usize;
            if len > MAX_REQUEST {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut buf = vec![0; len];
            stream.read_exact(&mut buf).await?;

            let response = if allowed {
                match serde_json::from_slice(&buf) {
                    Ok(request) => self
                        .answer(request)
                        .await
                        .unwrap_or_else(|e| Response::Error(e.to_string())),
                    Err(_) => Response::Error("daemon is a different version, restart it".into()),
                }
            } else {
                Response::Denied
            };
            stream.write_all(&encode(&response)?).await?;
        }
    }

    fn may_read(&self, uid: u32) -> bool {
        // SAFETY: geteuid has no preconditions and cannot fail.
        uid == 0 || uid == unsafe { libc::geteuid() } || self.allowed_uids.contains(&uid)
    }

    async fn answer(&self, request: Request) -> Result<Response, sqlx::Error> {
        Ok(match request {
            Request::History => Response::History(db::history(&self.pool).await?),
            Request::Processes { hours } => Response::Processes(
                process_recorder::recent_processes(&self.pool, &self.pending, hours).await?,
            ),
        })
    }
}

fn encode(message: &impl Serialize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0; 4];
    serde_json::to_writer(&mut buf, message)?;
    let len = u32::try_from(buf.len() - 4).map_err(|_| io::ErrorKind::InvalidData)?;
    buf[..4].copy_from_slice(&len.to_le_bytes());
    Ok(buf)
}

// ---- Client ----

/// A blocking connection to the daemon. Reconnects if the daemon restarts.
pub struct Client {
    path: PathBuf,
    stream: Option<StdUnixStream>,
}

pub enum Connect {
    Ready(Client),
    /// A system daemon is running, but this user may not read from it.
    Denied,
    NotRunning,
}

impl Client {
    /// Find a running daemon: the system-wide one, or else this user's own.
    pub fn connect() -> Connect {
        let mut denied = false;
        let paths = [Some(PathBuf::from(SYSTEM_SOCKET)), user_socket_path()];
        for path in paths.into_iter().flatten() {
            let mut client = Client { path, stream: None };
            match client.call(&Request::Processes { hours: 1 }) {
                Ok(Response::Denied) => denied = true,
                Ok(_) => return Connect::Ready(client),
                Err(_) => {}
            }
        }
        if denied {
            Connect::Denied
        } else {
            Connect::NotRunning
        }
    }

    pub fn history(&mut self) -> Result<db::History, Error> {
        match self.call(&Request::History)? {
            Response::History(history) => Ok(history),
            other => Err(unexpected(other)),
        }
    }

    pub fn processes(&mut self, hours: u32) -> Result<Vec<db::ProcessPeriodRow>, Error> {
        match self.call(&Request::Processes { hours })? {
            Response::Processes(rows) => Ok(rows),
            other => Err(unexpected(other)),
        }
    }

    fn call(&mut self, request: &Request) -> Result<Response, Error> {
        if let Some(stream) = &mut self.stream {
            if let Ok(response) = exchange(stream, request) {
                return Ok(response);
            }
            // The daemon may have restarted: try once more on a new connection.
            self.stream = None;
        }
        let mut stream = StdUnixStream::connect(&self.path).map_err(|_| "daemon not running")?;
        stream.set_read_timeout(Some(CLIENT_TIMEOUT))?;
        stream.set_write_timeout(Some(CLIENT_TIMEOUT))?;
        let response =
            exchange(&mut stream, request).map_err(|e| format!("daemon not responding: {e}"))?;
        self.stream = Some(stream);
        Ok(response)
    }
}

fn exchange<T: DeserializeOwned>(stream: &mut StdUnixStream, request: &Request) -> io::Result<T> {
    stream.write_all(&encode(request)?)?;
    let mut len = [0; 4];
    stream.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_RESPONSE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut buf = vec![0; len];
    stream.read_exact(&mut buf)?;
    Ok(serde_json::from_slice(&buf)?)
}

fn unexpected(response: Response) -> Error {
    match response {
        Response::Denied => "daemon refused access".into(),
        Response::Error(e) => e.into(),
        _ => "unexpected reply from daemon".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serve one in-memory database on a temporary socket and return a client for it.
    async fn start(allowed: bool, name: &str) -> (Client, PathBuf) {
        let path = std::env::temp_dir().join(format!("ambr-{}-{name}.sock", std::process::id()));
        let listener = bind(&path).unwrap();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db::init_db(&pool).await.unwrap();
        db::save_delta(&pool, "eth0", &1000, &2000).await.unwrap();
        let pending = processes::PendingBytes::default();
        pending
            .lock()
            .unwrap()
            .insert("curl".into(), (1024 * 1024, 0));
        let server = Server {
            pool,
            pending,
            allowed_uids: vec![],
        };
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let _ = server.serve(stream, allowed).await;
            }
        });
        let client = Client {
            path: path.clone(),
            stream: None,
        };
        (client, path)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_reads_history_and_unsaved_processes() {
        let (mut client, path) = start(true, "read").await;
        let rows = tokio::task::spawn_blocking(move || {
            assert_eq!(client.history().unwrap().hourly.len(), 1);
            client.processes(24).unwrap()
        })
        .await
        .unwrap();
        assert_eq!(rows[0].name, "curl");
        assert_eq!(rows[0].rx_mib, 1.0);
        // A second daemon must not take over a live socket.
        assert!(bind(&path).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_reports_denied() {
        let (mut client, path) = start(false, "denied").await;
        let result = tokio::task::spawn_blocking(move || client.processes(1)).await;
        assert_eq!(
            result.unwrap().unwrap_err().to_string(),
            "daemon refused access"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn only_listed_users_may_read() {
        let server = Server {
            pool: sqlx::SqlitePool::connect_lazy("sqlite::memory:").unwrap(),
            pending: Default::default(),
            allowed_uids: vec![4_000_001],
        };
        assert!(server.may_read(0));
        assert!(server.may_read(4_000_001));
        assert!(!server.may_read(4_000_002));
    }
}
