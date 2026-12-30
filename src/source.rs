//! Where the TUI gets recorded data: from a daemon, or from its own recorder.

use ambr::{db, process_recorder, processes, recorder};
use std::time::Duration;

type Error = Box<dyn std::error::Error + Send + Sync>;

pub enum Source {
    #[cfg(unix)]
    Daemon(ambr::daemon::Client),
    Local(Local),
}

/// Records in this process, for as long as the TUI is open.
pub struct Local {
    runtime: tokio::runtime::Runtime,
    pool: sqlx::SqlitePool,
    pending: processes::PendingBytes,
    label: &'static str,
}

impl Source {
    pub fn open() -> Result<Self, Error> {
        #[cfg(unix)]
        let label = match ambr::daemon::Client::connect() {
            ambr::daemon::Connect::Ready(client) => return Ok(Source::Daemon(client)),
            ambr::daemon::Connect::Denied => {
                "no access to the daemon: run sudo ambr service install"
            }
            ambr::daemon::Connect::NotRunning => "recording while open",
        };
        #[cfg(not(unix))]
        let label = "recording while open";

        let runtime = crate::runtime()?;
        let pool = runtime.block_on(db::open(&ambr::default_db_path()?))?;
        let pool_rec = pool.clone();
        runtime.spawn(async move {
            let _ = recorder::run_recorder(pool_rec, 10).await;
        });
        let pending = processes::spawn_process_sampler(Duration::from_millis(200));
        let (pool_pr, pending_pr) = (pool.clone(), pending.clone());
        runtime.spawn(async move {
            let _ = process_recorder::run_process_recorder(pool_pr, pending_pr).await;
        });
        Ok(Source::Local(Local {
            runtime,
            pool,
            pending,
            label,
        }))
    }

    /// Short description for the status bar.
    pub fn label(&self) -> &'static str {
        match self {
            #[cfg(unix)]
            Source::Daemon(_) => "daemon",
            Source::Local(local) => local.label,
        }
    }

    pub fn history(&mut self) -> Result<db::History, Error> {
        match self {
            #[cfg(unix)]
            Source::Daemon(client) => client.history(),
            Source::Local(l) => Ok(l.runtime.block_on(db::history(&l.pool))?),
        }
    }

    pub fn processes(&mut self, hours: u32) -> Result<Vec<db::ProcessPeriodRow>, Error> {
        match self {
            #[cfg(unix)]
            Source::Daemon(client) => client.processes(hours),
            Source::Local(l) => Ok(l.runtime.block_on(process_recorder::recent_processes(
                &l.pool, &l.pending, hours,
            ))?),
        }
    }

    /// Save anything counted since the last periodic flush.
    pub fn close(self) -> Result<(), Error> {
        match self {
            #[cfg(unix)]
            Source::Daemon(_) => Ok(()),
            Source::Local(l) => Ok(l
                .runtime
                .block_on(process_recorder::flush(&l.pool, &l.pending))?),
        }
    }
}
