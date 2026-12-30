//! Collects interface and process traffic in memory and saves it once a minute.

use crate::interfaces::{InterfaceCounters, InterfaceDelta};
use crate::processes::{add_counts, ByteCounts, PendingBytes};
use crate::{budget, db, processes};
use std::fs::{File, TryLockError};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How often to read interface counters. An adapter that is unplugged loses at most
/// this much traffic.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(10);
const PROCESS_INTERVAL: Duration = Duration::from_millis(200);
/// Queries save first so that they are up to date, but not more often than this.
const QUERY_FLUSH_SECONDS: i64 = 5;

/// Seconds since the Unix epoch.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Claim the right to record into the database at `path`, for as long as the result is
/// held. Two recorders would double the totals. Returns `None` if another ambr has it.
pub fn lock(path: &Path) -> std::io::Result<Option<File>> {
    let file = File::create(path.with_extension("lock"))?;
    match file.try_lock() {
        Err(TryLockError::WouldBlock) => Ok(None),
        // Some file systems cannot lock. Recording matters more there.
        Ok(()) | Err(TryLockError::Error(_)) => Ok(Some(file)),
    }
}

pub struct Recorder {
    pool: sqlx::SqlitePool,
    interfaces: Mutex<Interfaces>,
    processes: PendingBytes,
    /// Process traffic taken from `processes` since this recorder started. Only changed
    /// while `processes` is locked, so that the two always add up.
    taken: Mutex<ByteCounts>,
    display_only: bool,
}

struct Interfaces {
    counters: InterfaceCounters,
    /// Traffic not yet saved.
    pending: Vec<InterfaceDelta>,
    /// When everything counted so far was last taken for saving.
    last_flush: i64,
    /// When a query last caused a flush.
    last_query: i64,
}

impl Interfaces {
    fn sample(&mut self) {
        let new = self.counters.sample();
        self.add(new);
    }

    fn add(&mut self, deltas: Vec<InterfaceDelta>) {
        for d in deltas {
            if d.rx == 0 && d.tx == 0 {
                continue;
            }
            match self.pending.iter_mut().find(|p| p.name == d.name) {
                Some(p) => {
                    p.rx += d.rx;
                    p.tx += d.tx;
                }
                None => self.pending.push(d),
            }
        }
    }
}

impl Recorder {
    pub fn new(pool: sqlx::SqlitePool, processes: PendingBytes) -> Self {
        Self {
            pool,
            interfaces: Mutex::new(Interfaces {
                counters: InterfaceCounters::new(),
                pending: Vec::new(),
                last_flush: now(),
                last_query: 0,
            }),
            processes,
            taken: Mutex::default(),
            display_only: false,
        }
    }

    /// Answer queries without recording anything.
    pub fn display_only(pool: sqlx::SqlitePool) -> Self {
        Self {
            display_only: true,
            ..Self::new(pool, PendingBytes::default())
        }
    }

    /// Start counting, and save every minute. Must be called within a Tokio runtime.
    pub fn start(pool: sqlx::SqlitePool) -> Arc<Self> {
        let processes = processes::spawn_process_sampler(PROCESS_INTERVAL);
        let recorder = Arc::new(Self::new(pool, processes));
        tokio::spawn(Arc::clone(&recorder).run());
        recorder
    }

    async fn run(self: Arc<Self>) {
        let mut last_compact = None;
        loop {
            // Tidy up at startup and then hourly.
            let hour = now() / 3600;
            if last_compact != Some(hour) {
                match db::compact(&self.pool, now()).await {
                    Ok(()) => last_compact = Some(hour),
                    Err(e) => eprintln!("ambr recorder: failed to compact history: {e}"),
                }
            }

            // Save as each minute ends, so that its traffic lands in the right bucket.
            let minute = now() / 60;
            while now() / 60 == minute {
                let left = Duration::from_secs(60 - now().rem_euclid(60) as u64);
                tokio::time::sleep(left.min(SAMPLE_INTERVAL)).await;
                if let Ok(mut interfaces) = self.interfaces.lock() {
                    interfaces.sample();
                }
            }
            if let Err(e) = self.flush().await {
                eprintln!("ambr recorder: failed to save traffic: {e}");
            }
        }
    }

    /// Save everything counted so far. If that fails it is kept for the next attempt.
    pub async fn flush(&self) -> Result<(), sqlx::Error> {
        if self.display_only {
            return Ok(());
        }
        let Ok((interfaces, minute)) = self.interfaces.lock().map(|mut i| {
            i.sample();
            let now = now();
            // This traffic began at the previous flush. If that was long ago, the machine
            // was asleep and the traffic is from after it woke.
            let start = i.last_flush.clamp(now - 60, now);
            i.last_flush = now;
            (std::mem::take(&mut i.pending), start - start.rem_euclid(60))
        }) else {
            return Ok(());
        };
        let processes = self
            .processes
            .lock()
            .map(|mut p| {
                let counts = std::mem::take(&mut *p);
                if let Ok(mut taken) = self.taken.lock() {
                    add_counts(&mut taken, counts.clone());
                }
                counts
            })
            .unwrap_or_default();
        if interfaces.is_empty() && processes.is_empty() {
            return Ok(());
        }

        let result = db::save(&self.pool, minute, &interfaces, &processes).await;
        if result.is_err() {
            if let Ok(mut guard) = self.interfaces.lock() {
                guard.add(interfaces);
            }
            if let (Ok(mut pending), Ok(mut taken)) = (self.processes.lock(), self.taken.lock()) {
                for (name, (rx, tx)) in &processes {
                    if let Some(total) = taken.get_mut(name) {
                        total.0 -= rx;
                        total.1 -= tx;
                    }
                }
                add_counts(&mut pending, processes);
            }
        }
        result
    }

    async fn prepare_query(&self) -> Result<(), sqlx::Error> {
        reload_time_zone();
        let recent = self.interfaces.lock().is_ok_and(|mut i| {
            let recent = (0..QUERY_FLUSH_SECONDS).contains(&(now() - i.last_query));
            if !recent {
                i.last_query = now();
            }
            recent
        });
        if recent {
            return Ok(());
        }
        self.flush().await
    }

    /// Usage by hour, day, week and month.
    pub async fn history(&self) -> Result<db::History, sqlx::Error> {
        self.prepare_query().await?;
        db::history(&self.pool, now()).await
    }

    /// Usage over the last `hours` hours: per app, and in total.
    pub async fn apps(&self, hours: u32) -> Result<(Vec<db::AppUsage>, db::Usage), sqlx::Error> {
        self.prepare_query().await?;
        let since = now() - i64::from(hours) * 3600;
        Ok((
            db::app_usage(&self.pool, since).await?,
            db::interface_total(&self.pool, since).await?,
        ))
    }

    /// Running byte counts per app, for working out current speeds.
    pub fn live_apps(&self) -> ByteCounts {
        let Ok(pending) = self.processes.lock() else {
            return ByteCounts::new();
        };
        let mut counts = self.taken.lock().map(|t| t.clone()).unwrap_or_default();
        add_counts(&mut counts, pending.clone());
        counts
    }

    pub async fn budget(&self) -> Result<Option<budget::Status>, sqlx::Error> {
        self.prepare_query().await?;
        budget::status(&self.pool, now()).await
    }

    pub async fn set_budget(&self, request: Option<budget::Request>) -> Result<(), sqlx::Error> {
        reload_time_zone();
        self.flush().await?;
        budget::set(&self.pool, request, now()).await
    }
}

/// Notice if the system's time zone changed since startup, e.g. while travelling.
fn reload_time_zone() {
    #[cfg(unix)]
    {
        extern "C" {
            fn tzset();
        }
        // SAFETY: tzset takes no arguments and does its own locking.
        unsafe { tzset() }
    }
}
