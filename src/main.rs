use ambr::{db, live, processes, recorder};
use std::time::Duration;

mod tui;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(unix)]
    if std::env::args().nth(1).as_deref() == Some("daemon") {
        return ambr::daemon::run_daemon().await;
    }

    let db_path = ambr::default_db_path()?;
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(options).await?;
    db::init_db(&pool).await?;

    // If a daemon is running it does the recording, and this process only displays.
    #[cfg(unix)]
    let from_daemon = {
        let live_state = live::SharedLiveSnapshot::default();
        let process_state = processes::SharedProcessSnapshot::default();
        ambr::daemon::try_connect_daemon(live_state.clone(), process_state)
            .await
            .then_some(live_state)
    };
    #[cfg(not(unix))]
    let from_daemon: Option<live::SharedLiveSnapshot> = None;

    let (live_state, own_processes) = if let Some(live_state) = from_daemon {
        (live_state, None)
    } else {
        let pool_rec = pool.clone();
        tokio::spawn(async move {
            let _ = recorder::run_recorder(pool_rec, 10).await;
        });
        let live_state = live::spawn_live_sampler(Duration::from_millis(200));
        let process_state = processes::spawn_process_sampler(Duration::from_millis(200));
        let pool_pr = pool.clone();
        let process_state_pr = process_state.clone();
        tokio::spawn(async move {
            let _ = ambr::process_recorder::run_process_recorder(pool_pr, process_state_pr).await;
        });
        (live_state, Some(process_state))
    };

    let pool_tui = pool.clone();
    let live_state_tui = live_state.clone();
    let result = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        tui::run_tui(&pool_tui, rt.handle().clone(), live_state_tui)
    })
    .await;

    // Save what was counted since the last periodic flush.
    if let Some(state) = own_processes {
        if let Err(e) = ambr::process_recorder::flush(&pool, &state).await {
            eprintln!("ambr: failed to save the last process counts: {e}");
        }
    }

    result.expect("TUI thread panicked")?;

    Ok(())
}
