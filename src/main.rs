use ambr::{db, live, processes, recorder};
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod tui;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let subcommand = std::env::args().nth(1);

    #[cfg(unix)]
    if subcommand.as_deref() == Some("daemon") {
        return ambr::daemon::run_daemon().await;
    }

    let db_path = ambr::default_db_path()?;
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(options).await?;
    db::init_db(&pool).await?;

    let live_state: live::SharedLiveSnapshot;

    #[cfg(unix)]
    {
        let empty_live = Arc::new(Mutex::new(live::LiveSnapshot::default()));
        let empty_proc = Arc::new(Mutex::new(processes::ProcessSnapshot::default()));
        if ambr::daemon::try_connect_daemon(empty_live.clone(), empty_proc).await {
            live_state = empty_live;
        } else {
            let pool_rec = pool.clone();
            tokio::spawn(async move {
                let _ = recorder::run_recorder(pool_rec, 10).await;
            });
            live_state = live::spawn_live_sampler(Duration::from_millis(200));
            let process_state = processes::spawn_process_sampler(Duration::from_millis(200));
            let pool_pr = pool.clone();
            tokio::spawn(async move {
                let _ = ambr::process_recorder::run_process_recorder(pool_pr, process_state).await;
            });
        }
    }

    #[cfg(not(unix))]
    {
        let pool_rec = pool.clone();
        tokio::spawn(async move {
            let _ = recorder::run_recorder(pool_rec, 10).await;
        });
        live_state = live::spawn_live_sampler(Duration::from_millis(200));
        let process_state = processes::spawn_process_sampler(Duration::from_millis(200));
        let pool_pr = pool.clone();
        tokio::spawn(async move {
            let _ = ambr::process_recorder::run_process_recorder(pool_pr, process_state).await;
        });
    }

    let pool_tui = pool.clone();
    let live_state_tui = live_state.clone();
    let result = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        tui::run_tui(&pool_tui, rt.handle().clone(), live_state_tui)
    })
    .await;

    result.expect("TUI thread panicked")?;

    Ok(())
}
