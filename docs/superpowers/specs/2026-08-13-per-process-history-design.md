# Per-Process History

> **Update (2026-12-30):** the recorder no longer computes deltas from snapshots. That lost
> each process's first minute, and lost processes that lived under a minute entirely. Samplers
> now add counted bytes to `ProcessSnapshot::pending`, which the recorder drains every 60s and
> on shutdown. The "Process recorder" steps and "Final-chunk loss" limitation below are obsolete.
>
> Usage is now stored in one-minute buckets that are merged into local hours after two days
> (`src/db.rs`), so the data model below and the "Hourly resolution" limitation are too.

## Overview

Add persistent per-process network-traffic history to `ambr`, so users can audit which
applications consumed how much data over a given time window (the core ISP-audit use case).

Per-process traffic is aggregated into **hourly buckets keyed by process name**, retained for
**12 months**, and surfaced in the TUI by replacing the current real-time "Processes" tab with a
"Process History" tab that supports time-range selection.

## Goals

- Persist per-process Rx/Tx byte totals per hour in SQLite.
- Answer "which app consumed how much data in the last 1h / 24h / 7d / 30d / 90d?".
- Replace the ephemeral "since start" Processes tab with a DB-backed history view.
- Keep write volume low (hourly buckets, 60s flush cadence, not per-sample).

## Non-goals

- Sub-hour granularity (the finest unit is the hour bucket).
- Per-connection or per-interface-per-process attribution.
- A separate daemon protocol change; the existing socket snapshot format is left untouched.

## Current state

- Per-process tracking is in-memory only: `processes::ProcessSnapshot` (`Vec<ProcessUsage>`),
  sampled at ~200ms by eBPF kprobes (Linux) or pnet capture + `lsof`/`netstat` (macOS/Windows).
- `ProcessUsage` exposes only `rx_mib`/`tx_mib`/`total_mib` (f64), losing raw bytes.
- The TUI "Processes" tab renders the live snapshot directly.
- The interface-level `recorder` writes 10s byte deltas to the `traffic` table (SQLite WAL).

## Design

### Data model

New table in `src/db.rs`, created in `init_db` alongside `traffic`:

```sql
CREATE TABLE IF NOT EXISTS process_traffic (
    process_name TEXT NOT NULL,
    hour         TEXT NOT NULL,        -- 'YYYY-MM-DD HH:00' (UTC, strftime format)
    rx_bytes     INTEGER NOT NULL,
    tx_bytes     INTEGER NOT NULL,
    PRIMARY KEY (process_name, hour)
);
CREATE INDEX IF NOT EXISTS idx_process_traffic_hour ON process_traffic(hour);
```

- Composite PK `(process_name, hour)` enables idempotent upsert accumulation.
- `hour` uses the same `strftime` format as the existing `traffic` timestamp, so both tables
  follow identical time semantics.
- Bytes are stored raw (integers), avoiding float rounding.

### Raw byte fields on `ProcessUsage`

`ProcessUsage` gains `rx_bytes: u64` and `tx_bytes: u64` fields (the existing `*_mib` f64 fields
remain for display). The samplers already hold raw bytes before their MiB conversion, so this is
a pure additive change:

- `ebpf.rs`: `totals: HashMap<pid, (u64, u64)>` → populate raw bytes directly.
- `processes/linux.rs` (pnet): `pid_totals: HashMap<pid, (u64, u64, String)>` → same.
- `processes/macos.rs` / `processes/windows.rs`: same.
- `daemon.rs` `SnapshotMessage`/`ProcessMessage`: keep MiB on the wire (unchanged) — raw bytes
  are only needed in-process by the recorder, not by clients.

### Process recorder (`src/process_recorder.rs`)

A new background task, spawned from `main.rs` (standalone mode) and `daemon.rs` (daemon mode),
alongside the existing interface `recorder`. It runs every **60 seconds**:

1. Lock and clone the shared `ProcessSnapshot`.
2. For each `(pid, name, rx_bytes, tx_bytes)`, compute deltas against a `last_seen:
   HashMap<i32, (u64, u64)>` using `saturating_sub`.
3. Sum deltas by `name` into `HashMap<String, (u64, u64)>`.
4. Update `last_seen` per PID.
5. For each name with a non-zero delta, upsert into the current hour bucket:

```sql
INSERT INTO process_traffic (process_name, hour, rx_bytes, tx_bytes)
VALUES (?, ?, ?, ?)
ON CONFLICT (process_name, hour) DO UPDATE SET
    rx_bytes = rx_bytes + excluded.rx_bytes,
    tx_bytes = tx_bytes + excluded.tx_bytes;
```

The hour bucket string is computed in Rust from `chrono` (already a dependency), matching
`strftime('%Y-%m-%d %H:00')` semantics.

**Retention** — on a slower interval (once per day), run:

```sql
DELETE FROM process_traffic WHERE hour < datetime('now', '-12 months');
```

`run_process_recorder` accepts the `SqlitePool` and the `SharedProcessSnapshot`; errors are
logged via `eprintln!` (matching the interface recorder) rather than silently dropped.

### Queries (`src/db.rs`)

```rust
pub struct ProcessPeriodRow {
    pub name: String,
    pub rx_mib: f64,
    pub tx_mib: f64,
    pub total_mib: f64,
}

pub async fn process_usage_since(
    pool: &SqlitePool,
    since: &str, // e.g. "-1 hours", "-24 hours", "-7 days", "-30 days", "-90 days"
) -> Result<Vec<ProcessPeriodRow>, sqlx::Error>;
```

Implemented as:

```sql
SELECT process_name,
       SUM(rx_bytes) AS rx,
       SUM(tx_bytes) AS tx
FROM process_traffic
WHERE hour >= datetime('now', ?)
GROUP BY process_name
ORDER BY (rx + tx) DESC;
```

The `since` string is bound as a SQL parameter (not string-interpolated), so the time-window
values come from a fixed enum of allowed ranges in the TUI, not arbitrary user input.

### UI changes (`src/tui.rs`)

- Replace tab 5 "Processes (p)" with **"Process History (p)"**.
- A time-range selector row at the top of the tab: `1h / 24h / 7d / 30d / 90d`.
  - `Up`/`Down` (currently no-op arms) cycle the selected range.
  - The selected range maps to a fixed `since` string via a `match` on the range enum.
- Body: a table with columns `Process | ↓ Rx (MiB) | ↑ Tx (MiB) | Total (MiB)`, sorted desc.
- Data is read from the DB via `process_usage_since` (pool + `rt.block_on`), matching the existing
  `refresh_history` pattern. Refresh happens on tab switch and on range change.
- Remove `App::refresh_processes` and the live-snapshot `ProcessRow` rendering path; the
  `ProcessSnapshot` is no longer displayed by the TUI.
- Empty state: show the existing "run with sudo / no data yet" hint when the table is empty.
- Tab count stays at 7; no new key bindings. `p` still jumps to Process History.

### Wiring (`src/main.rs`, `src/daemon.rs`)

- Standalone: after spawning `processes::spawn_process_sampler`, spawn
  `process_recorder::run_process_recorder(pool.clone(), process_state.clone())`.
- Daemon: same, using the daemon's pool and sampler snapshot.
- The TUI no longer requires `process_state` in `run_tui`; it reads process history from the
  pool. (The daemon socket still sends process data; the client simply no longer renders it.)

## Error handling

- Recorder DB failures: logged, not fatal (recorder keeps running).
- Query failures in the TUI: leave the table empty (same as `refresh_history`).
- `process_usage_since` returns `sqlx::Error`; callers treat it as non-fatal.

## Testing

Integration tests in `tests/tests.rs` (in-memory SQLite):

1. `init_db` creates both `traffic` and `process_traffic`.
2. Upsert accumulation: two inserts for the same `(name, hour)` sum correctly.
3. `process_usage_since` returns per-process totals ordered desc, and only rows within the window.
4. Retention delete removes rows older than 12 months while keeping recent rows.
5. Raw-byte fields on `ProcessUsage` round-trip correctly through a mock snapshot → recorder
   delta computation (if a unit test for the delta helper is added).

## Known limitations

- **Final-chunk loss on process death**: the eBPF sampler prunes dead PIDs (removing their
  entries), so a process's last <60s of traffic before exit may not reach a bucket. Negligible
  for auditing.
- **Name collisions**: processes sharing a name are merged into one bucket (intended — auditing
  is per-application, not per-PID).
- **Hourly resolution**: the "1h" range is "this hour so far" with up to 60s of flush lag.
- **Name truncation**: Linux `comm` is 15 chars; a later follow-up can prefer `exe`/`cmdline`.

## Out of scope

- Sub-hour / per-sample process history.
- Per-process-per-interface breakdown.
- Changing the daemon socket protocol to drop process payloads.
