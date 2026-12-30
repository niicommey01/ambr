# ambr

Know where your data goes. ambr is a small **terminal app** that records network usage by app and by interface, shows what is using the network right now, and tells you whether your data plan will last.

### Screenshots

Sample data:

| Budget | Usage | Apps |
|--------|-------|------|
| ![Budget tab](.github/assets/budget.png) | ![Usage tab](.github/assets/usage.png) | ![Apps tab](.github/assets/apps.png) |

---

## Features

- **Now** – Current speed, with a graph, and which apps and interfaces are behind it. Updates every second.
- **Usage** – History by hour, day, week and month.
- **Apps** – Usage per app over the last hour, 24 hours, 7, 30 or 90 days, and how much of all traffic could be matched to an app.
- **Budget** – Set your plan's limit and reset day to see what is left, how much you can use each day, and when you would run out at your current pace.
- **Small** – A 2.5 MB program. With the service installed, the interface and the service each use around 5 MB of memory.
- **Cross-platform** – Runs on Linux, macOS, and Windows (Rust + `sysinfo` + `crossterm`/`ratatui`).

---

## Requirements

- A terminal (e.g. Linux terminal, macOS Terminal/iTerm2, Windows Terminal, PowerShell).  
- No Rust or other build tools are required if you use the pre-built artifacts (see Installation).

---

## Installation

Download the artifact for your platform from the [Releases](https://github.com/niicommey01/ambr/releases) page, then unpack and run.

| Platform | Artifact | Unpack | Run |
|----------|----------|--------|-----|
| **Linux x86_64** | [`ambr-linux_amd64.tar.gz`](https://github.com/niicommey01/ambr/releases/download/v0.1.0/ambr-linux_amd64.tar.gz) | `tar -xzf ambr-linux_amd64.tar.gz && cd ambr-linux_amd64` | `./ambr` |
| **Linux arm64** (e.g. Raspberry Pi 4) | [`ambr-linux_arm64.tar.gz`](https://github.com/niicommey01/ambr/releases/download/v0.1.0/ambr-linux_arm64.tar.gz) | `tar -xzf ambr-linux_arm64.tar.gz && cd ambr-linux_arm64` | `./ambr` |
| **Windows x86_64** | [`ambr-windows_amd64.zip`](https://github.com/niicommey01/ambr/releases/download/v0.1.0/ambr-windows_amd64.zip) | Unzip, then open a terminal in the folder | `ambr.exe` |
| **macOS Intel** | [`ambr-darwin_amd64.tar.gz`](https://github.com/niicommey01/ambr/releases/download/v0.1.0/ambr-darwin_amd64.tar.gz) | `tar -xzf ambr-darwin_amd64.tar.gz && cd ambr-darwin_amd64` | `./ambr` |
| **macOS Apple Silicon** (M1/M2/M3) | [`ambr-darwin_arm64.tar.gz`](https://github.com/niicommey01/ambr/releases/download/v0.1.0/ambr-darwin_arm64.tar.gz) | `tar -xzf ambr-darwin_arm64.tar.gz && cd ambr-darwin_arm64` | `./ambr` |

The database is stored in a fixed location so you can run `ambr` from any directory:
- **Linux:** `~/.local/share/ambr/ambr.db` (or `$XDG_DATA_HOME/ambr/ambr.db` if set)
- **macOS:** `~/Library/Application Support/ambr/ambr.db`
- **Windows:** `%LOCALAPPDATA%\ambr\ambr.db`
- **Service, or ambr run as root:** `/var/lib/ambr/ambr.db` (macOS: `/Library/Application Support/ambr/ambr.db`)

### Install to PATH (optional)

To run `ambr` from anywhere, copy the **binary** (not the folder) into a directory on your PATH:

**Linux / macOS:**

```bash
# Unpack the tarball, then copy only the binary
tar -xzf ambr-linux_amd64.tar.gz
sudo cp ambr-linux_amd64/ambr /usr/local/bin/ambr
sudo chmod +x /usr/local/bin/ambr
```

Then run `ambr` from any directory. You can remove the `ambr-linux_amd64` folder after copying.  
(Use `ambr-linux_arm64/ambr` or `ambr-darwin_*/ambr` for arm64 Linux or macOS.)

**Windows:** Add the folder containing `ambr.exe` to your PATH, or run `ambr.exe` by full path.

---

## Usage

From the folder where you unpacked the artifact (or where the `ambr` / `ambr.exe` binary lives):

```bash
./ambr          # Linux / macOS
ambr.exe       # Windows (in PowerShell or cmd)
```

You can run `ambr` from any directory; the database is stored in your user data directory (see Installation).

### Record all the time (Linux)

Without a daemon, ambr records only while it is open, and seeing traffic per process needs root. Install the background service once to fix both:

```bash
sudo ./ambr service install
```

Then run `ambr` as your normal user. The top right corner shows a green `● recording` when it is connected.

The command copies ambr to `/usr/local/bin`, starts a systemd service with only the privileges it needs, and copies any history you already have. Data is kept in `/var/lib/ambr`.

Usage history is private, so only root and the user who ran `sudo` can read it. To give another user access, have them run the same command. To update, run it again from the new version; the interface and the service must be the same version.

`sudo ambr service uninstall` removes the service and keeps your history.

### Daemon mode without systemd (macOS and Linux)

```bash
sudo ambr daemon --allow-uid "$(id -u)"
```

Run without `sudo`, the daemon records interfaces only, and serves just the user running it.

### Key bindings

| Key | Action |
|-----|--------|
| **←** **→**, **Tab**, **1**–**4** | Switch tabs |
| **h** **d** **w** **m** | Usage by hour, day, week or month |
| **Space** | Next period or time range |
| **↑** **↓**, **PgUp** **PgDn** | Scroll |
| **e** | Set or change the budget (on the Budget tab) |
| **?** | Help |
| **q**, **Esc** | Quit |

---

## Data budget

Press **e** on the Budget tab, or use the command line:

```bash
ambr budget set 50GB 14        # 50 GB, resetting on day 14 of each month
ambr budget set 50GB 30d 12GB  # every 30 days from today, with 12 GB already used
ambr budget                    # show it
ambr budget clear
```

The forecast uses your average over the last 7 days, and appears after a day of recording. `▲ even pace` marks where usage would be if spread evenly over the cycle.

ambr only measures the computer it runs on. If other devices share the plan, enter the amount your provider reports as "used so far"; it applies until the next reset. With the service, everyone who has access to it shares one budget.

---

## How it counts

**Units** – Decimal, as internet providers use: 1 GB is 1000 MB. Times are local, and weeks start on Monday.

**What counts towards totals** – Only real network links: Wi-Fi, Ethernet, mobile and tethering. Loopback traffic never leaves your machine, and VPN, container and bridge traffic is already counted on the link that carries it. The Now tab still lists those interfaces, marked "not in total".

Traffic is saved once a minute, and while you look at recorded data. After two days, minutes are merged into hours to keep the database small. Interface history is kept indefinitely and process history for 12 months.

---

## Configuration

- **Database path** – Stored in the user data directory (`~/.local/share/ambr/` on Linux, `~/Library/Application Support/ambr/` on macOS, `%LOCALAPPDATA%\ambr\` on Windows). The app creates the directory on first run.

---

## For developers

Clone the repo and build from source. Requires [Rust](https://rustup.rs) 1.89+.

```bash
git clone https://github.com/niicommey01/ambr.git
cd ambr
cargo build --release
```

**Optional: eBPF (Linux)** – For more accurate per-process network attribution, you can build with the `ebpf` feature. This compiles the `ambr-ebpf` crate (kprobes on TCP/UDP send/recv) and requires the **nightly** toolchain and the BPF target:

```bash
cargo install bpf-linker
rustup toolchain install nightly --component rust-src
cargo build --release --features ebpf
```

To run the eBPF-based sampler you typically need **root** (or capabilities that allow loading/attaching BPF programs). A common starting point is:

```bash
sudo ./target/release/ambr service install
```

The daemon and client work without eBPF; the current Linux process view uses `/proc` + raw packet capture. When `ebpf` is enabled, the daemon will try to use eBPF first and fall back automatically if eBPF can’t attach.

The two methods count slightly differently:

- **eBPF** counts the bytes each process sent and received, excluding packet headers and loopback. It includes processes that exit quickly.
- **Packet capture** includes TCP/UDP headers, so totals are slightly higher. Traffic whose process exits before it can be looked up is listed as `(unattributed)`.

**Per-process tracking on Windows** – The standard Windows build does not track processes, because capturing packets needs [Npcap](https://npcap.com). To enable it, install Npcap and its SDK, then build with `--features npcap`. That binary will not start on a machine without Npcap.

Binary: `target/release/ambr` (or `ambr.exe` on Windows). To install into your PATH: `cargo install --path .`.

### Building release artifacts

Scripts in `scripts/` produce the same artifacts offered in [Releases](https://github.com/niicommey01/ambr/releases).

**Linux (amd64 + arm64)** – from Linux:

```bash
sudo apt install gcc-aarch64-linux-gnu   # Debian/Ubuntu, for arm64
./scripts/build-release-tarballs.sh
```

Output: `dist/ambr-linux_amd64.tar.gz`, `dist/ambr-linux_arm64.tar.gz`. The repo’s `.cargo/config.toml` sets the arm64 linker.

**Windows (amd64)** – from Linux (cross-compile, no Windows needed):

```bash
# Full MinGW toolchain (gcc + binutils including dlltool)
sudo apt install mingw-w64 binutils-mingw-w64-x86-64
./scripts/build-windows.sh
```

Output: `dist/ambr-windows_amd64.zip` (GNU build, no VC++ Redistributable required).

**macOS (Intel + Apple Silicon)** – run on a Mac:

```bash
./scripts/build-darwin.sh
```

Output: `dist/ambr-darwin_amd64.tar.gz`, `dist/ambr-darwin_arm64.tar.gz`. For CI, use a job with `runs-on: macos-latest`.

**Manual:** `cargo build --release` for the current OS; or `rustup target add <target>` then `cargo build --release --target <target>` for other targets. On Windows (MSVC), users may need the [Visual C++ Redistributable](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist).

### Development

```bash
cargo build          # debug build
cargo run            # run (debug)
cargo test           # all tests (integration tests in tests/tests.rs)
cargo test --test tests   # integration tests only
cargo fmt
cargo clippy
```

### Project structure

```
ambr/
├── src/
│   ├── main.rs              # Command line
│   ├── ui/                  # Interface: state and keys, drawing, tests
│   ├── source.rs            # Where the interface gets data: a daemon, or its own recorder
│   ├── daemon.rs            # Daemon, and the client that talks to it
│   ├── service.rs           # systemd service install/uninstall
│   ├── live.rs              # Current speeds
│   ├── budget.rs            # Data budgets and forecasts
│   ├── recorder.rs          # Collects both and saves them every minute
│   ├── processes/           # Per-process byte counting (packet capture, per OS)
│   ├── ebpf.rs              # Per-process byte counting (eBPF)
│   ├── interfaces.rs        # Interface counters, and which ones count towards totals
│   ├── db.rs                # SQLite schema and queries
│   └── date.rs, format.rs   # Dates and sizes
├── ambr-ebpf/               # Kernel side of the eBPF counter
├── contrib/ambr.service     # systemd unit
├── tests/
└── scripts/                 # Build scripts for release artifacts
```

## Tech stack

| Crate     | Purpose                          |
|----------|-----------------------------------|
| **ratatui** + **crossterm** | TUI and terminal control        |
| **sqlx** (SQLite) | Database and async queries      |
| **sysinfo**      | Network interface stats         |
| **tokio**        | Async runtime and background task |

---

## License
This project is licensed under the MIT License - see the [LICENSE](LICENSE) file for details.