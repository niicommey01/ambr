mod source;
mod tui;

type Error = Box<dyn std::error::Error + Send + Sync>;

const USAGE: &str = "\
ambr - network usage by interface and process

Usage:
  ambr                     Open the interface
  ambr daemon              Record in the background (macOS and Linux)
  ambr service install     Record at all times, as a system service (Linux, needs sudo)
  ambr service uninstall   Remove the service, keeping recorded history
  ambr --version
  ambr --help";

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ambr: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] => tui::run_tui(source::Source::open()?)?.close(),
        ["-h" | "--help"] => {
            println!("{USAGE}");
            Ok(())
        }
        ["-V" | "--version"] => {
            println!("ambr {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        #[cfg(unix)]
        ["daemon", options @ ..] => {
            runtime()?.block_on(ambr::daemon::run_daemon(parse_allowed_uids(options)?))
        }
        #[cfg(target_os = "linux")]
        ["service", "install"] => ambr::service::install(),
        #[cfg(target_os = "linux")]
        ["service", "uninstall"] => ambr::service::uninstall(),
        // Internal: used by `service install`.
        #[cfg(target_os = "linux")]
        ["service", "export-history", path] => {
            runtime()?.block_on(ambr::service::export_history(path.as_ref()))
        }
        _ => Err(format!("unknown arguments\n\n{USAGE}").into()),
    }
}

/// One worker thread is plenty: ambr's async work is timers, a socket and small queries.
fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
}

#[cfg(unix)]
fn parse_allowed_uids(options: &[&str]) -> Result<Vec<u32>, Error> {
    options
        .chunks(2)
        .map(|pair| match pair {
            ["--allow-uid", uid] => uid
                .parse()
                .map_err(|_| format!("bad user id: {uid}").into()),
            _ => Err(format!("unknown option: {}", pair[0]).into()),
        })
        .collect()
}
