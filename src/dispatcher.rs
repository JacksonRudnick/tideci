//! Starts queued runs (design §7.2). The queue is the runs with status `queued` in the database,
//! so it survives restarts. Each started run gets its own blocking thread.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sqlx::SqlitePool;
use tokio::runtime::Handle;

use crate::db::runs;
use crate::lifecycle::{self, Claimed};
use crate::stop::Cancel;

/// How often the queue is checked.
const POLL_EVERY: Duration = Duration::from_secs(1);

pub async fn run(pool: SqlitePool, data_dir: PathBuf) {
    let handle = Handle::current();
    let mut tick = tokio::time::interval(POLL_EVERY);
    loop {
        tick.tick().await;
        let (queued, mut busy) = match (runs::queued(&pool).await, runs::busy_jobs(&pool).await) {
            (Ok(queued), Ok(busy)) => (queued, busy),
            (Err(e), _) | (_, Err(e)) => {
                eprintln!("cannot read the queue: {e}");
                continue;
            }
        };
        for (run_id, job_id) in queued {
            // One run per job at a time: its runs share the workspace.
            if busy.contains(&job_id) {
                continue;
            }
            let claimed = match runs::claim(&pool, run_id).await {
                Ok(Some((job_id, number, version))) => {
                    busy.push(job_id);
                    Claimed {
                        run_id,
                        job_id,
                        number,
                        version,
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
            tokio::task::spawn_blocking(move || {
                lifecycle::execute(&pool, &handle, &data_dir, &claimed, cancel);
            });
        }
    }
}
