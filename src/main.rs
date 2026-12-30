mod source;
mod ui;

type Error = Box<dyn std::error::Error + Send + Sync>;

const USAGE: &str = "\
ambr - network usage by interface and process

Usage:
  ambr                     Open the interface
  ambr budget              Show your data budget
  ambr budget set 50GB 14  Budget 50 GB, resetting on day 14 of each month
  ambr budget set 50GB 30d 12GB
                           Every 30 days, with 12 GB already used
  ambr budget clear        Remove the budget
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
        [] => ui::run(source::Source::open(true)?)?.close(),
        ["-h" | "--help"] => {
            println!("{USAGE}");
            Ok(())
        }
        ["-V" | "--version"] => {
            println!("ambr {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["budget"] => show_budget(&mut source::Source::open(false)?),
        ["budget", "clear"] => {
            source::Source::open(false)?.set_budget(None)?;
            println!("Budget removed.");
            Ok(())
        }
        ["budget", "set", limit, reset, used @ ..] if used.len() <= 1 => {
            let used = used.first().unwrap_or(&"");
            let request = ambr::budget::Request::parse(limit, reset, used)?;
            let mut source = source::Source::open(false)?;
            source.set_budget(Some(request))?;
            show_budget(&mut source)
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

fn show_budget(source: &mut source::Source) -> Result<(), Error> {
    use ambr::format::bytes;
    let Some(b) = source.budget()? else {
        println!("No budget set. Example: ambr budget set 50GB 14");
        return Ok(());
    };
    println!(
        "{} of {} used, {} left",
        bytes(b.used),
        bytes(b.limit),
        bytes(b.left())
    );
    println!("{}", b.outlook());
    println!("Resets {}", b.ends.with_weekday());
    Ok(())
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
