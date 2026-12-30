//! Where the interface gets recorded data: from a daemon, or from its own recorder.

#[cfg(unix)]
use ambr::daemon::{Client, Connect, Request, Response};
use ambr::processes::ByteCounts;
use ambr::{
    budget, db,
    recorder::{self, Recorder},
};
use std::sync::Arc;

type Error = Box<dyn std::error::Error + Send + Sync>;

pub enum Source {
    #[cfg(unix)]
    Daemon(Client),
    Local(Local),
}

/// Reads the database in this process, and usually records into it.
pub struct Local {
    runtime: tokio::runtime::Runtime,
    recorder: Arc<Recorder>,
    /// Held while recording.
    _lock: Option<std::fs::File>,
    label: &'static str,
}

/// Send a request to the daemon and unwrap the matching reply.
#[cfg(unix)]
macro_rules! ask {
    ($client:expr, $request:expr, $reply:pat => $value:expr) => {
        match $client.call(&$request)? {
            $reply => Ok($value),
            _ => Err("unexpected reply from the daemon".into()),
        }
    };
}

impl Source {
    /// Connect to a daemon. If there is none, open the database here, and record into it
    /// for as long as this is open if `record` is set.
    pub fn open(record: bool) -> Result<Self, Error> {
        #[allow(unused_mut)]
        let mut label = "records only while open";
        #[cfg(unix)]
        match Client::connect() {
            Connect::Ready(client) => return Ok(Source::Daemon(client)),
            Connect::Mismatch => {
                return Err("the background service is a different version of ambr.\n\
                     Update it with: sudo ambr service install (using the newer ambr)"
                    .into())
            }
            Connect::Denied => label = "no access to the service",
            Connect::NotRunning => {}
        }

        let path = ambr::default_db_path()?;
        // If another ambr is already recording here, only display: both adding to the
        // same totals would double them.
        let lock = if record { recorder::lock(&path)? } else { None };
        if record && lock.is_none() {
            label = "recorded by another ambr";
        }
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

    /// Short description of how recording works, and whether it is always on.
    pub fn label(&self) -> (&'static str, bool) {
        match self {
            #[cfg(unix)]
            Source::Daemon(_) => ("recording", true),
            Source::Local(local) => (local.label, false),
        }
    }

    pub fn history(&mut self) -> Result<db::History, Error> {
        match self {
            #[cfg(unix)]
            Source::Daemon(c) => ask!(c, Request::History, Response::History(h) => h),
            Source::Local(l) => Ok(l.runtime.block_on(l.recorder.history())?),
        }
    }

    /// Usage over the last `hours` hours: per app, and in total.
    pub fn apps(&mut self, hours: u32) -> Result<(Vec<db::AppUsage>, db::Usage), Error> {
        match self {
            #[cfg(unix)]
            Source::Daemon(c) => {
                ask!(c, Request::Apps { hours }, Response::Apps(apps, total) => (apps, total))
            }
            Source::Local(l) => Ok(l.runtime.block_on(l.recorder.apps(hours))?),
        }
    }

    pub fn live_apps(&mut self) -> Result<ByteCounts, Error> {
        match self {
            #[cfg(unix)]
            Source::Daemon(c) => ask!(c, Request::LiveApps, Response::LiveApps(counts) => counts),
            Source::Local(l) => Ok(l.recorder.live_apps()),
        }
    }

    pub fn budget(&mut self) -> Result<Option<budget::Status>, Error> {
        match self {
            #[cfg(unix)]
            Source::Daemon(c) => ask!(c, Request::Budget, Response::Budget(status) => status),
            Source::Local(l) => Ok(l.runtime.block_on(l.recorder.budget())?),
        }
    }

    /// Set the budget, or remove it.
    pub fn set_budget(&mut self, budget: Option<budget::Request>) -> Result<(), Error> {
        match self {
            #[cfg(unix)]
            Source::Daemon(c) => ask!(c, Request::SetBudget(budget), Response::Done => ()),
            Source::Local(l) => Ok(l.runtime.block_on(l.recorder.set_budget(budget))?),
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
