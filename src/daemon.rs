//! The background daemon, and the client the TUI uses to talk to it.
//!
//! The daemon records traffic and owns the database. Run as root it serves the whole
//! machine from `/run/ambr/ambr.sock`; otherwise it serves only the user running it.
//!
//! Each message is a little-endian `u32` length followed by that much JSON. The client
//! sends a [`Request`] and gets one [`Response`] back.

use crate::processes::ByteCounts;
use crate::recorder::{self, Recorder};
use crate::{budget, db};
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
/// Increase whenever a message changes.
const PROTOCOL: u32 = 2;
const MAX_REQUEST: usize = 4 * 1024;
const MAX_RESPONSE: usize = 16 * 1024 * 1024;
const CLIENT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum Request {
    /// Always the first request, so that mismatched versions are noticed.
    Hello,
    History,
    /// Usage over the last `hours` hours, per app and in total.
    Apps {
        hours: u32,
    },
    /// Running byte counts per app.
    LiveApps,
    Budget,
    SetBudget(Option<budget::Request>),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum Response {
    /// The daemon's [`PROTOCOL`].
    Hello(u32),
    History(db::History),
    Apps(Vec<db::AppUsage>, db::Usage),
    LiveApps(ByteCounts),
    Budget(Option<budget::Status>),
    Done,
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
    recorder: Arc<Recorder>,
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

    let path = crate::default_db_path()?;
    let _lock = recorder::lock(&path)?.ok_or("another ambr is recording; close it first")?;
    let pool = db::open(&path).await?;
    let recorder = Recorder::start(pool);
    eprintln!("ambr daemon: listening on {}", socket.display());

    let server = Arc::new(Server {
        recorder,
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
    server.recorder.flush().await?;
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
            Request::Hello => Response::Hello(PROTOCOL),
            Request::History => Response::History(self.recorder.history().await?),
            Request::Apps { hours } => {
                let (apps, total) = self.recorder.apps(hours).await?;
                Response::Apps(apps, total)
            }
            Request::LiveApps => Response::LiveApps(self.recorder.live_apps()),
            Request::Budget => Response::Budget(self.recorder.budget().await?),
            Request::SetBudget(request) => {
                self.recorder.set_budget(request).await?;
                Response::Done
            }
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
    /// The daemon is a different version of ambr.
    Mismatch,
    NotRunning,
}

impl Client {
    /// Find a running daemon: the system-wide one, or else this user's own.
    pub fn connect() -> Connect {
        let mut denied = false;
        let paths = [Some(PathBuf::from(SYSTEM_SOCKET)), user_socket_path()];
        for path in paths.into_iter().flatten() {
            let mut client = Client { path, stream: None };
            match client.exchange(&Request::Hello) {
                Ok(Response::Hello(PROTOCOL)) => return Connect::Ready(client),
                Ok(Response::Denied) => denied = true,
                Ok(_) => return Connect::Mismatch,
                Err(_) => {}
            }
        }
        if denied {
            Connect::Denied
        } else {
            Connect::NotRunning
        }
    }

    /// Send a request, turning refusals and failures into errors.
    pub fn call(&mut self, request: &Request) -> Result<Response, Error> {
        match self.exchange(request)? {
            Response::Denied => Err("daemon refused access".into()),
            Response::Error(e) => Err(e.into()),
            response => Ok(response),
        }
    }

    fn exchange(&mut self, request: &Request) -> Result<Response, Error> {
        if let Some(stream) = &mut self.stream {
            if let Ok(response) = send(stream, request) {
                return Ok(response);
            }
            // The daemon may have restarted: try once more on a new connection.
            self.stream = None;
        }
        let mut stream = StdUnixStream::connect(&self.path).map_err(|_| "daemon not running")?;
        stream.set_read_timeout(Some(CLIENT_TIMEOUT))?;
        stream.set_write_timeout(Some(CLIENT_TIMEOUT))?;
        let response =
            send(&mut stream, request).map_err(|e| format!("daemon not responding: {e}"))?;
        self.stream = Some(stream);
        Ok(response)
    }
}

fn send<T: DeserializeOwned>(stream: &mut StdUnixStream, request: &Request) -> io::Result<T> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processes::PendingBytes;

    /// Serve one in-memory database on a temporary socket and return a client for it.
    async fn start(allowed: bool, name: &str) -> (Client, PathBuf) {
        let path = std::env::temp_dir().join(format!("ambr-{}-{name}.sock", std::process::id()));
        let listener = bind(&path).unwrap();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db::init(&pool).await.unwrap();
        let eth0 = crate::interfaces::InterfaceDelta {
            name: "eth0".into(),
            counted: true,
            rx: 1000,
            tx: 2000,
        };
        db::save(&pool, crate::recorder::now(), &[eth0], &Default::default())
            .await
            .unwrap();
        let pending = PendingBytes::default();
        pending
            .lock()
            .unwrap()
            .insert("curl".into(), (1024 * 1024, 0));
        let server = Server {
            recorder: Arc::new(Recorder::new(pool, pending)),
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
    async fn client_reads_history_and_unsaved_apps() {
        let (mut client, path) = start(true, "read").await;
        let rows = tokio::task::spawn_blocking(move || {
            let Response::History(h) = client.call(&Request::History).unwrap() else {
                panic!("wrong reply");
            };
            assert_eq!(h.hours.len(), 1);
            match client.call(&Request::Apps { hours: 24 }).unwrap() {
                Response::Apps(apps, _) => apps,
                _ => panic!("wrong reply"),
            }
        })
        .await
        .unwrap();
        assert_eq!(rows[0].name, "curl");
        assert_eq!(rows[0].usage.rx, 1024 * 1024);
        // A second daemon must not take over a live socket.
        assert!(bind(&path).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_reports_denied() {
        let (mut client, path) = start(false, "denied").await;
        let result = tokio::task::spawn_blocking(move || client.call(&Request::History)).await;
        assert_eq!(
            result.unwrap().unwrap_err().to_string(),
            "daemon refused access"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn only_listed_users_may_read() {
        let server = Server {
            recorder: Arc::new(Recorder::new(
                sqlx::SqlitePool::connect_lazy("sqlite::memory:").unwrap(),
                PendingBytes::default(),
            )),
            allowed_uids: vec![4_000_001],
        };
        assert!(server.may_read(0));
        assert!(server.may_read(4_000_001));
        assert!(!server.may_read(4_000_002));
    }
}
