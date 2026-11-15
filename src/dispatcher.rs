//! Starts queued runs (design §7.2). The queue is the runs with status `queued` in the database,
//! so it survives restarts. Each started run gets its own blocking thread.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sqlx::SqlitePool;
use tokio::runtime::Handle;

use crate::db::runs;
use crate::db::settings;
use crate::db::{self, DEFAULT_MAX_CONCURRENT};
use crate::lifecycle::{self, Claimed};
use crate::stop::Cancel;

/// How often the queue is checked.
const POLL_EVERY: Duration = Duration::from_secs(1);

pub async fn run(pool: SqlitePool, data_dir: PathBuf) {
    let handle = Handle::current();
    let mut tick = tokio::time::interval(POLL_EVERY);
    // The cancel signal of each run this dispatcher started, while it may still be running.
    let mut cancels: HashMap<i64, Arc<Cancel>> = HashMap::new();
    loop {
        tick.tick().await;
        if let Err(e) = runs::cancel_queued(&pool).await {
            eprintln!("cannot cancel queued runs: {e}");
        }
        let running = match runs::running(&pool).await {
            Ok(running) => running,
            Err(e) => {
                eprintln!("cannot read the running runs: {e}");
                continue;
            }
        };
        for (run_id, _, _) in running.iter().filter(|(_, _, cancel)| *cancel) {
            if let Some(cancel) = cancels.get(run_id).filter(|c| !c.requested()) {
                cancel.request();
            }
        }
        cancels.retain(|run_id, _| running.iter().any(|(id, _, _)| id == run_id));

        let (mut slots, mut busy, queued) = match plan(&pool).await {
            Ok(plan) => plan,
            Err(e) => {
                eprintln!("cannot read the queue: {e}");
                continue;
            }
        };
        for (run_id, job_id) in queued {
            // At most the limit may run at once, and one run per job: its runs share the workspace.
            if slots == 0 {
                break;
            }
            if busy.contains(&job_id) {
                continue;
            }
            let claimed = match runs::claim(&pool, run_id).await {
                Ok(Some((job_id, number, request))) => {
                    busy.push(job_id);
                    slots -= 1;
                    Claimed {
                        run_id,
                        job_id,
                        number,
                        request,
                    }
                }
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("cannot start run {run_id}: {e}");
                    continue;
                }
            };
            let (pool, handle, data_dir) = (pool.clone(), handle.clone(), data_dir.clone());
            let cancel = Arc::new(Cancel::default());
            cancels.insert(run_id, Arc::clone(&cancel));
            tokio::task::spawn_blocking(move || {
                lifecycle::execute(&pool, &handle, &data_dir, &claimed, cancel);
            });
        }
    }
}

/// How many runs may start now, which jobs already have a run going, and the queued runs oldest
/// first. The limit is read on every pass, so a change applies without a restart.
async fn plan(pool: &SqlitePool) -> db::Result<(usize, Vec<i64>, Vec<(i64, i64)>)> {
    let limit = settings::get_i64(pool, "max_concurrent", DEFAULT_MAX_CONCURRENT).await?;
    let running = runs::running(pool).await?;
    let slots = usize::try_from(limit)
        .unwrap_or(0)
        .saturating_sub(running.len());
    let busy = running.iter().map(|(_, job_id, _)| *job_id).collect();
    Ok((slots, busy, runs::queued(pool).await?))
}
