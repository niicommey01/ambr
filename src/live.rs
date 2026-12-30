//! Per-interface traffic since this ambr session started, for the Live tab.
//!
//! Reading interface counters needs no privileges, so the TUI does it directly whether
//! or not a daemon is running.

use crate::db::LiveInterfaceRow;
use std::collections::HashMap;
use sysinfo::Networks;

const MIB: f64 = 1024.0 * 1024.0;

#[derive(Default)]
struct Counter {
    last: (u64, u64),
    total: (u64, u64),
}

pub struct LiveCounter {
    networks: Networks,
    interfaces: HashMap<String, Counter>,
}

impl LiveCounter {
    /// Start counting from now.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let mut counter = Self {
            networks: Networks::new_with_refreshed_list(),
            interfaces: HashMap::new(),
        };
        counter.update();
        counter
    }

    pub fn refresh(&mut self) {
        self.networks.refresh(true);
        self.update();
    }

    fn update(&mut self) {
        for (name, data) in &self.networks {
            let now = (data.total_received(), data.total_transmitted());
            if let Some(c) = self.interfaces.get_mut(name) {
                // A counter that went backwards was reset, e.g. by a driver reload.
                c.total.0 += now.0.saturating_sub(c.last.0);
                c.total.1 += now.1.saturating_sub(c.last.1);
                c.last = now;
            } else {
                let counter = Counter {
                    last: now,
                    total: (0, 0),
                };
                self.interfaces.insert(name.clone(), counter);
            }
        }
    }

    /// Received, transmitted and total MiB over all interfaces.
    pub fn total_mib(&self) -> (f64, f64, f64) {
        let (rx, tx) = self
            .interfaces
            .values()
            .fold((0, 0), |sum, c| (sum.0 + c.total.0, sum.1 + c.total.1));
        (rx as f64 / MIB, tx as f64 / MIB, (rx + tx) as f64 / MIB)
    }

    /// Totals per interface, busiest first.
    pub fn by_interface(&self) -> Vec<LiveInterfaceRow> {
        let mut rows: Vec<LiveInterfaceRow> = self
            .interfaces
            .iter()
            .map(|(name, c)| LiveInterfaceRow {
                interface: name.clone(),
                rx_mib: c.total.0 as f64 / MIB,
                tx_mib: c.total.1 as f64 / MIB,
                total_mib: (c.total.0 + c.total.1) as f64 / MIB,
            })
            .collect();
        rows.sort_by(|a, b| {
            b.total_mib
                .total_cmp(&a.total_mib)
                .then_with(|| a.interface.cmp(&b.interface))
        });
        rows
    }
}
