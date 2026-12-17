//! Starts queued runs (design §7.2). The queue is the runs with status `queued` in the database,
//! so it survives restarts. Each started run gets its own blocking thread.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Waker};
use std::time::{Duration, Instant};

use sqlx::SqlitePool;
use tokio::runtime::Handle;

use crate::db::runs::{self, Queued, Running};
use crate::db::settings;
use crate::db::{self, DEFAULT_MAX_CONCURRENT};
use crate::lifecycle::{self, Claimed, Context};
use crate::logs;
use crate::stop::Cancel;

/// How often the queue is checked.
const POLL_EVERY: Duration = Duration::from_secs(1);

pub async fn run(
    pool: SqlitePool,
    data_dir: PathBuf,
    logs: logs::Registry,
    shutdown: impl Future<Output = ()>,
) {
    // Runs that were running when the daemon last stopped can no longer finish.
    if let Err(e) =
        runs::interrupt_running(&pool, "the daemon stopped while this run was running").await
    {
        eprintln!("cannot mark interrupted runs: {e}");
    }
    let context = Context {
        pool: pool.clone(),
        handle: Handle::current(),
        data_dir,
        logs,
    };
    let mut tick = tokio::time::interval(POLL_EVERY);
    tokio::pin!(shutdown);
    // The cancel signal of each run this dispatcher started, while it may still be running.
    let mut cancels: HashMap<i64, Arc<Cancel>> = HashMap::new();
    'dispatch: loop {
        tokio::select! {
            _ = &mut shutdown => break,
            _ = tick.tick() => {}
        }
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
        for run in running.iter().filter(|run| run.cancel_requested) {
            if let Some(cancel) = cancels.get(&run.run_id).filter(|c| !c.requested()) {
                cancel.request();
            }
        }
        cancels.retain(|run_id, _| running.iter().any(|run| run.run_id == *run_id));

        let (mut slots, mut busy, queued) = match plan(&pool).await {
            Ok(plan) => plan,
            Err(e) => {
                eprintln!("cannot read the queue: {e}");
                continue;
            }
        };
        for queued in queued {
            // At most the limit may run at once, and one run per job: its runs share the workspace.
            if slots == 0 {
                break;
            }
            if busy.contains(&queued.job_id) {
                continue;
            }
            // A stop that came during this pass must not start another run.
            if shutting_down(shutdown.as_mut()) {
                break 'dispatch;
            }
            let claimed = match runs::claim(&pool, queued.run_id).await {
                Ok(Some((job_id, number, request))) => {
                    busy.push(job_id);
                    slots -= 1;
                    Claimed {
                        run_id: queued.run_id,
                        job_id,
                        number,
                        request,
                    }
                }
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("cannot start run {}: {e}", queued.run_id);
                    continue;
                }
            };
            let context = context.clone();
            let cancel = Arc::new(Cancel::default());
            cancels.insert(queued.run_id, Arc::clone(&cancel));
            tokio::task::spawn_blocking(move || {
                lifecycle::execute(&context, &claimed, cancel);
            });
        }
    }

    stop_running(&pool, &cancels).await;
}

/// Whether shutdown has been requested, checked without waiting. Its waker is a no-op, so the
/// shutdown future is only polled here, never woken by this check; the loop's own poll wakes it.
fn shutting_down(shutdown: Pin<&mut impl Future<Output = ()>>) -> bool {
    shutdown
        .poll(&mut TaskContext::from_waker(Waker::noop()))
        .is_ready()
}

/// How many runs may start now, which jobs already have a run going, and the queued runs oldest
/// first. The limit is read on every pass, so a change applies without a restart.
async fn plan(pool: &SqlitePool) -> db::Result<(usize, Vec<i64>, Vec<Queued>)> {
    let limit = settings::get_i64(pool, "max_concurrent", DEFAULT_MAX_CONCURRENT).await?;
    let running: Vec<Running> = runs::running(pool).await?;
    let slots = usize::try_from(limit)
        .unwrap_or(0)
        .saturating_sub(running.len());
    let busy = running.iter().map(|run| run.job_id).collect();
    Ok((slots, busy, runs::queued(pool).await?))
}

/// How long running runs get to stop, `always` included, before their jobs are killed.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(60);

/// How long killed runs get to record their end, before they are marked interrupted.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// Stops the runs still going: each gets a cancel, so its `always` runs. After the grace period
/// their jobs are killed, and any run that still has not ended is marked interrupted.
async fn stop_running(pool: &SqlitePool, cancels: &HashMap<i64, Arc<Cancel>>) {
    let deadline = Instant::now() + SHUTDOWN_GRACE;
    for cancel in cancels.values() {
        cancel.set_shutdown_deadline(deadline);
        if !cancel.requested() {
            cancel.request();
        }
    }
    if wait_until_idle(pool, deadline).await {
        return;
    }
    // A second request kills the jobs that are still running.
    for cancel in cancels.values() {
        cancel.request();
    }
    if !wait_until_idle(pool, Instant::now() + KILL_WAIT).await {
        let note = "the daemon stopped before this run finished";
        if let Err(e) = runs::interrupt_running(pool, note).await {
            eprintln!("cannot mark interrupted runs: {e}");
        }
    }
}

/// Waits until no run is running or the deadline passes. Returns whether none was running.
async fn wait_until_idle(pool: &SqlitePool, deadline: Instant) -> bool {
    loop {
        if Instant::now() >= deadline {
            return false;
        }
        if matches!(runs::running(pool).await, Ok(running) if running.is_empty()) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
