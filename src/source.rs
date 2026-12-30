//! Where the TUI gets recorded data: from a daemon, or from its own recorder.

use ambr::{
    db,
    recorder::{self, Recorder},
};
use std::sync::Arc;

type Error = Box<dyn std::error::Error + Send + Sync>;

pub enum Source {
    #[cfg(unix)]
    Daemon(ambr::daemon::Client),
    Local(Local),
}

/// Records in this process, for as long as the TUI is open.
pub struct Local {
    runtime: tokio::runtime::Runtime,
    recorder: Arc<Recorder>,
    /// Held while recording.
    _lock: Option<std::fs::File>,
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

        let path = ambr::default_db_path()?;
        // If another ambr is already recording here, only display: both adding to the
        // same totals would double them.
        let lock = recorder::lock(&path)?;
        let label = match lock {
            Some(_) => label,
            None => "recorded by another open ambr",
        };

        let runtime = crate::runtime()?;
        let pool = runtime.block_on(db::open(&path))?;
        let recorder = {
            // `start` spawns onto the current runtime.
            let _guard = runtime.enter();
            match lock {
                Some(_) => Recorder::start(pool),
                None => Arc::new(Recorder::display_only(pool)),
            }
        };
        Ok(Source::Local(Local {
            runtime,
            recorder,
            _lock: lock,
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
            Source::Local(l) => Ok(l.runtime.block_on(l.recorder.history())?),
        }
    }

    pub fn processes(&mut self, hours: u32) -> Result<Vec<db::ProcessRow>, Error> {
        match self {
            #[cfg(unix)]
            Source::Daemon(client) => client.processes(hours),
            Source::Local(l) => Ok(l.runtime.block_on(l.recorder.process_usage(hours))?),
        }
    }

    /// Save anything counted since the last periodic flush.
    pub fn close(self) -> Result<(), Error> {
        match self {
            #[cfg(unix)]
            Source::Daemon(_) => Ok(()),
            Source::Local(l) => Ok(l.runtime.block_on(l.recorder.flush())?),
        }
    }
}
