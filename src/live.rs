//! What is happening on the network right now: speeds, and totals since ambr was opened.
//!
//! Reading interface counters needs no privileges, so the interface does it directly
//! whether or not a daemon is running. Counts per app come from whoever records them.

use crate::db::Usage;
use crate::interfaces::InterfaceCounters;
use crate::processes::ByteCounts;
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

/// Samples kept for the graph, enough for a very wide terminal.
const HISTORY: usize = 600;
/// App speeds are averaged over this many samples, as counts arrive in small batches.
const SPEED_SAMPLES: usize = 3;
/// Apps stay listed for this many samples after their last traffic.
const LISTED_SAMPLES: usize = 10;
/// After a longer gap than this, older samples say nothing about the current speed.
const MAX_GAP: Duration = Duration::from_secs(5);

/// Bytes per second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Speed {
    pub rx: f64,
    pub tx: f64,
}

impl Speed {
    fn new(usage: Usage, elapsed: Duration) -> Self {
        let seconds = elapsed.as_secs_f64().max(0.001);
        Self {
            rx: usage.rx as f64 / seconds,
            tx: usage.tx as f64 / seconds,
        }
    }

    pub fn total(self) -> f64 {
        self.rx + self.tx
    }
}

/// Current speed, and total since ambr was opened.
#[derive(Clone, Debug, PartialEq)]
pub struct Activity {
    pub name: String,
    /// Whether this is part of the overall numbers.
    pub counted: bool,
    pub speed: Speed,
    pub total: Usage,
}

pub struct LiveInterfaces {
    counters: InterfaceCounters,
    interfaces: BTreeMap<String, Activity>,
    history: VecDeque<Speed>,
    last: Instant,
}

impl LiveInterfaces {
    /// Start counting from now.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let mut live = Self {
            counters: InterfaceCounters::new(),
            interfaces: BTreeMap::new(),
            history: VecDeque::new(),
            last: Instant::now(),
        };
        live.sample();
        live.history.clear();
        live
    }

    pub fn sample(&mut self) {
        let now = Instant::now();
        let elapsed = now - self.last;
        self.last = now;
        for activity in self.interfaces.values_mut() {
            activity.speed = Speed::default();
        }
        for d in self.counters.sample() {
            let new = Usage { rx: d.rx, tx: d.tx };
            let activity = self
                .interfaces
                .entry(d.name.clone())
                .or_insert_with(|| Activity {
                    name: d.name,
                    counted: d.counted,
                    speed: Speed::default(),
                    total: Usage::default(),
                });
            activity.speed = Speed::new(new, elapsed);
            activity.total.rx += new.rx;
            activity.total.tx += new.tx;
        }
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(self.speed());
    }

    fn counted(&self) -> impl Iterator<Item = &Activity> {
        self.interfaces.values().filter(|i| i.counted)
    }

    pub fn speed(&self) -> Speed {
        self.counted().fold(Speed::default(), |sum, i| Speed {
            rx: sum.rx + i.speed.rx,
            tx: sum.tx + i.speed.tx,
        })
    }

    pub fn total(&self) -> Usage {
        self.counted().fold(Usage::default(), |sum, i| Usage {
            rx: sum.rx + i.total.rx,
            tx: sum.tx + i.total.tx,
        })
    }

    /// Speed at each past sample, oldest first.
    pub fn history(&self) -> &VecDeque<Speed> {
        &self.history
    }

    /// Interfaces in the total first, then by traffic.
    pub fn interfaces(&self) -> Vec<Activity> {
        let mut rows: Vec<Activity> = self.interfaces.values().cloned().collect();
        rows.sort_by_key(|i| (!i.counted, std::cmp::Reverse(i.total.total())));
        rows
    }
}

/// Works out app speeds from running byte counts.
#[derive(Default)]
pub struct LiveApps {
    /// Counts when ambr was opened.
    first: ByteCounts,
    samples: VecDeque<(Instant, ByteCounts)>,
}

impl LiveApps {
    pub fn add(&mut self, now: Instant, counts: ByteCounts) {
        match self.samples.back() {
            None => self.first = counts.clone(),
            Some((last, _)) if now - *last > MAX_GAP => self.samples.clear(),
            Some(_) => {}
        }
        if self.samples.len() > LISTED_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back((now, counts));
    }

    /// Recently active apps, fastest first.
    pub fn apps(&self) -> Vec<Activity> {
        let (Some((_, listed)), Some((now, counts))) = (self.samples.front(), self.samples.back())
        else {
            return Vec::new();
        };
        let start = self.samples.len().saturating_sub(SPEED_SAMPLES + 1);
        let (then, before) = &self.samples[start];

        let mut apps: Vec<Activity> = counts
            .iter()
            .filter(|(name, count)| listed.get(*name) != Some(count))
            .map(|(name, count)| Activity {
                name: name.clone(),
                counted: true,
                speed: Speed::new(since(*count, before.get(name)), *now - *then),
                total: since(*count, self.first.get(name)),
            })
            .collect();
        apps.sort_by(|a, b| {
            b.speed
                .total()
                .total_cmp(&a.speed.total())
                .then_with(|| b.total.total().cmp(&a.total.total()))
                .then_with(|| a.name.cmp(&b.name))
        });
        apps
    }
}

fn since(now: (u64, u64), before: Option<&(u64, u64)>) -> Usage {
    let before = match before {
        // Counts only go down if the recorder restarted from zero.
        Some(b) if b.0 <= now.0 && b.1 <= now.1 => *b,
        _ => (0, 0),
    };
    Usage {
        rx: now.0 - before.0,
        tx: now.1 - before.1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(items: &[(&str, u64)]) -> ByteCounts {
        items
            .iter()
            .map(|(n, rx)| (n.to_string(), (*rx, 0)))
            .collect()
    }

    #[test]
    fn app_speeds() {
        let mut live = LiveApps::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        assert!(live.apps().is_empty());
        // "old" was busy before ambr opened, and has done nothing since.
        live.add(at(0), counts(&[("old", 5000), ("curl", 1000)]));
        assert!(live.apps().is_empty());
        for s in 1..=5 {
            live.add(at(s), counts(&[("old", 5000), ("curl", 1000 + s * 200)]));
        }
        let apps = live.apps();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "curl");
        assert_eq!(apps[0].speed.rx, 200.0);
        assert_eq!(apps[0].total.rx, 1000);

        // Once it stops: no speed, then no longer listed.
        for s in 6..=9 {
            live.add(at(s), counts(&[("curl", 2000)]));
        }
        assert_eq!(live.apps()[0].speed.rx, 0.0);
        for s in 10..=20 {
            live.add(at(s), counts(&[("curl", 2000)]));
        }
        assert!(live.apps().is_empty());

        // The recorder restarts.
        live.add(at(21), counts(&[("curl", 300)]));
        assert_eq!(live.apps()[0].total.rx, 300);
        // Back on this tab after a long time: the jump is not a speed.
        live.add(at(100), counts(&[("curl", 9_000_000)]));
        assert!(live.apps().is_empty());
    }
}
