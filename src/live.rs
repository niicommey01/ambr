//! Per-interface traffic since this ambr session started, for the Live tab.
//!
//! Reading interface counters needs no privileges, so the TUI does it directly whether
//! or not a daemon is running.

use crate::interfaces::{InterfaceCounters, InterfaceDelta};
use std::collections::BTreeMap;

#[derive(Default)]
struct Total {
    counted: bool,
    rx: u64,
    tx: u64,
}

pub struct LiveCounter {
    counters: InterfaceCounters,
    totals: BTreeMap<String, Total>,
}

impl LiveCounter {
    /// Start counting from now.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let mut live = Self {
            counters: InterfaceCounters::new(),
            totals: BTreeMap::new(),
        };
        live.refresh();
        live
    }

    pub fn refresh(&mut self) {
        for d in self.counters.sample() {
            let total = self.totals.entry(d.name).or_default();
            total.counted = d.counted;
            total.rx += d.rx;
            total.tx += d.tx;
        }
    }

    /// Bytes received and transmitted over all interfaces that belong in totals.
    pub fn total(&self) -> (u64, u64) {
        self.totals
            .values()
            .filter(|t| t.counted)
            .fold((0, 0), |sum, t| (sum.0 + t.rx, sum.1 + t.tx))
    }

    /// Bytes per interface: those in the total first, then busiest first.
    pub fn by_interface(&self) -> Vec<InterfaceDelta> {
        let mut rows: Vec<InterfaceDelta> = self
            .totals
            .iter()
            .map(|(name, t)| InterfaceDelta {
                name: name.clone(),
                counted: t.counted,
                rx: t.rx,
                tx: t.tx,
            })
            .collect();
        rows.sort_by_key(|r| (!r.counted, std::cmp::Reverse(r.rx + r.tx)));
        rows
    }
}
