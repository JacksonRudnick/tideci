//! Runs: queuing them, the dispatcher's claims, and what a run records as it goes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::{Result, now};

/// What a manual run asked for beyond the job's saved settings. Stored as the run's trigger detail.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Request {
    /// A commit to run once, instead of the job's pinned or newest version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Param values for this run only, the highest layer (§4.2).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct RunRow {
    pub id: i64,
    pub number: i64,
    pub status: String,
    pub trigger_type: String,
    pub commit_sha: Option<String>,
    pub failed_step: Option<String>,
    pub error: Option<String>,
    pub fetch_warning: Option<String>,
    pub queued_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

#[derive(Debug)]
pub struct StepRow {
    pub idx: i64,
    pub name: String,
    pub status: String,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

/// Queues a manual run of a job, numbering it from the job's own counter. Returns the run's ID and
/// number.
pub async fn enqueue(pool: &SqlitePool, job_id: i64, request: &Request) -> Result<(i64, i64)> {
    let detail = serde_json::to_string(request)?;
    let mut tx = pool.begin().await?;
    let number = sqlx::query_scalar!(
        "UPDATE jobs SET next_run_number = next_run_number + 1 WHERE id = ?
         RETURNING next_run_number - 1 AS \"number!\"",
        job_id
    )
    .fetch_one(&mut *tx)
    .await?;
    let id = sqlx::query_scalar!(
        "INSERT INTO runs (job_id, number, status, trigger_type, trigger_detail, queued_at)
         VALUES (?, ?, 'queued', 'manual', ?, ?) RETURNING id AS \"id!\"",
        job_id,
        number,
        detail,
        now()
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((id, number))
}

/// A run waiting in the queue.
pub struct Queued {
    pub run_id: i64,
    pub job_id: i64,
}

/// A run in progress.
pub struct Running {
    pub run_id: i64,
    pub job_id: i64,
    pub cancel_requested: bool,
}

/// Queued runs, oldest first.
pub async fn queued(pool: &SqlitePool) -> Result<Vec<Queued>> {
    let rows = sqlx::query!("SELECT id, job_id FROM runs WHERE status = 'queued' ORDER BY id")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| Queued {
            run_id: row.id,
            job_id: row.job_id,
        })
        .collect())
}

/// The runs in progress.
pub async fn running(pool: &SqlitePool) -> Result<Vec<Running>> {
    let rows = sqlx::query!(
        "SELECT id, job_id, cancel_requested AS \"cancel_requested: bool\" FROM runs
         WHERE status = 'running'"
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Running {
            run_id: row.id,
            job_id: row.job_id,
            cancel_requested: row.cancel_requested,
        })
        .collect())
}

/// Marks a queued run as running, so only one dispatcher pass starts it. Returns the job, the run
/// number and what the run asked for, or nothing if the run was no longer queued.
pub async fn claim(pool: &SqlitePool, run_id: i64) -> Result<Option<(i64, i64, Request)>> {
    let claimed = sqlx::query!(
        "UPDATE runs SET status = 'running', started_at = ?
         WHERE id = ? AND status = 'queued' RETURNING job_id, number, trigger_detail",
        now(),
        run_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(claimed.map(|row| {
        let request = row
            .trigger_detail
            .as_deref()
            .and_then(|detail| serde_json::from_str(detail).ok())
            .unwrap_or_default();
        (row.job_id, row.number, request)
    }))
}

pub async fn list(pool: &SqlitePool, job_id: i64) -> Result<Vec<RunRow>> {
    let rows = sqlx::query_as!(
        RunRow,
        "SELECT r.id, r.number, r.status, r.trigger_type, v.commit_sha AS \"commit_sha?\",
            r.failed_step, r.error, r.fetch_warning, r.queued_at, r.started_at, r.finished_at
         FROM runs r LEFT JOIN job_file_versions v ON v.id = r.version_id
         WHERE r.job_id = ? ORDER BY r.number",
        job_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn set_version(pool: &SqlitePool, run_id: i64, version_id: i64) -> Result<()> {
    sqlx::query!(
        "UPDATE runs SET version_id = ? WHERE id = ?",
        version_id,
        run_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn save_params(
    pool: &SqlitePool,
    run_id: i64,
    params: &[(String, String)],
) -> Result<()> {
    let mut tx = pool.begin().await?;
    for (name, value) in params {
        sqlx::query!(
            "INSERT INTO run_params (run_id, name, value) VALUES (?, ?, ?)",
            run_id,
            name,
            value
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn start_step(pool: &SqlitePool, run_id: i64, idx: i64, name: &str) -> Result<()> {
    sqlx::query!(
        "INSERT INTO run_steps (run_id, idx, name, status, started_at) VALUES (?, ?, ?, 'running', ?)",
        run_id,
        idx,
        name,
        now()
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn end_step(pool: &SqlitePool, run_id: i64, idx: i64, status: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE run_steps SET status = ?, finished_at = ? WHERE run_id = ? AND idx = ?",
        status,
        now(),
        run_id,
        idx
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_failed_step(pool: &SqlitePool, run_id: i64, name: &str) -> Result<()> {
    sqlx::query!("UPDATE runs SET failed_step = ? WHERE id = ?", name, run_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Records that the job file came from a saved copy because the fetch failed.
pub async fn set_fetch_warning(pool: &SqlitePool, run_id: i64, warning: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE runs SET fetch_warning = ? WHERE id = ?",
        warning,
        run_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Ends a run with its final status. `error` explains a failure before or during the steps.
pub async fn finish(
    pool: &SqlitePool,
    run_id: i64,
    status: &str,
    error: Option<&str>,
) -> Result<()> {
    sqlx::query!(
        "UPDATE runs SET status = ?, error = ?, finished_at = ? WHERE id = ?",
        status,
        error,
        now(),
        run_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn steps(pool: &SqlitePool, run_id: i64) -> Result<Vec<StepRow>> {
    let rows = sqlx::query_as!(
        StepRow,
        "SELECT idx, name, status, started_at, finished_at FROM run_steps
         WHERE run_id = ? ORDER BY idx",
        run_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug)]
pub struct ParamRow {
    pub name: String,
    pub value: String,
}

/// The params a run used, with secret values as `***`.
pub async fn params(pool: &SqlitePool, run_id: i64) -> Result<Vec<ParamRow>> {
    let rows = sqlx::query_as!(
        ParamRow,
        "SELECT name, value FROM run_params WHERE run_id = ? ORDER BY name",
        run_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Queues a scheduled trigger, unless the job already has `cap` scheduled runs queued. Then the
/// trigger is recorded as a skipped run, so the skip shows up. Returns the number and whether it
/// was queued.
pub async fn enqueue_scheduled(
    pool: &SqlitePool,
    job_id: i64,
    cap: i64,
    next_due_at: Option<i64>,
) -> Result<(i64, bool)> {
    let mut tx = pool.begin().await?;
    let queued = sqlx::query_scalar!(
        "SELECT COUNT(*) AS \"queued!\" FROM runs
         WHERE job_id = ? AND trigger_type = 'schedule' AND status = 'queued'",
        job_id
    )
    .fetch_one(&mut *tx)
    .await?;
    let full = queued >= cap;
    let number = sqlx::query_scalar!(
        "UPDATE jobs SET next_run_number = next_run_number + 1 WHERE id = ?
         RETURNING next_run_number - 1 AS \"number!\"",
        job_id
    )
    .fetch_one(&mut *tx)
    .await?;
    let status = if full { "skipped" } else { "queued" };
    let error = full.then(|| format!("the queue is full: {cap} scheduled runs are already queued"));
    sqlx::query!(
        "INSERT INTO runs (job_id, number, status, trigger_type, error, queued_at)
         VALUES (?, ?, ?, 'schedule', ?, ?)",
        job_id,
        number,
        status,
        error,
        now()
    )
    .execute(&mut *tx)
    .await?;
    if let Some(due) = next_due_at {
        sqlx::query!("UPDATE jobs SET next_due_at = ? WHERE id = ?", due, job_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok((number, !full))
}

/// A run in progress or waiting in the queue, with the step it is on.
#[derive(Debug)]
pub struct ActiveRun {
    pub id: i64,
    pub job_id: i64,
    pub job_name: String,
    pub number: i64,
    pub status: String,
    pub queued_at: i64,
    pub started_at: Option<i64>,
    pub current_step: Option<String>,
}

/// Every running and queued run, oldest first.
pub async fn active(pool: &SqlitePool) -> Result<Vec<ActiveRun>> {
    let rows = sqlx::query_as!(
        ActiveRun,
        "SELECT r.id, r.job_id, j.name AS job_name, r.number, r.status, r.queued_at,
            r.started_at,
            (SELECT s.name FROM run_steps s
             WHERE s.run_id = r.id AND s.status = 'running' ORDER BY s.idx DESC LIMIT 1)
                AS current_step
         FROM runs r JOIN jobs j ON j.id = r.job_id
         WHERE r.status IN ('running', 'queued')
         ORDER BY CASE WHEN r.status = 'running' THEN 0 ELSE 1 END, r.id",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The latest run status of each job that has run at least once.
pub async fn latest_statuses(pool: &SqlitePool) -> Result<BTreeMap<i64, String>> {
    let rows = sqlx::query!(
        "SELECT job_id, status FROM runs
         WHERE (job_id, number) IN (SELECT job_id, MAX(number) FROM runs GROUP BY job_id)",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.job_id, row.status))
        .collect())
}

/// One run with its job's name, for the run page.
#[derive(Debug)]
pub struct RunDetail {
    pub id: i64,
    pub job_id: i64,
    pub job_name: String,
    pub number: i64,
    pub status: String,
    pub trigger_type: String,
    pub commit_sha: Option<String>,
    pub fetch_warning: Option<String>,
    pub failed_step: Option<String>,
    pub error: Option<String>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub cancel_requested: bool,
}

pub async fn detail(pool: &SqlitePool, run_id: i64) -> Result<Option<RunDetail>> {
    let row = sqlx::query_as!(
        RunDetail,
        "SELECT r.id, r.job_id, j.name AS job_name, r.number, r.status, r.trigger_type,
            v.commit_sha, r.fetch_warning, r.failed_step, r.error,
            r.started_at, r.finished_at,
            r.cancel_requested AS \"cancel_requested: bool\"
         FROM runs r
         JOIN jobs j ON j.id = r.job_id
         LEFT JOIN job_file_versions v ON v.id = r.version_id
         WHERE r.id = ?",
        run_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// How many runs a job has recorded.
pub async fn count_for_job(pool: &SqlitePool, job_id: i64) -> Result<i64> {
    let count = sqlx::query_scalar!(
        "SELECT COUNT(*) AS \"n!\" FROM runs WHERE job_id = ?",
        job_id
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}

pub async fn running_count(pool: &SqlitePool, job_id: i64) -> Result<i64> {
    let count = sqlx::query_scalar!(
        "SELECT COUNT(*) AS \"n!\" FROM runs WHERE job_id = ? AND status = 'running'",
        job_id
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// The last decisive outcome before `run_id`: passed or a failure. Cancelled, interrupted and
/// skipped runs are ignored, so they neither break nor extend a failure streak.
pub async fn previous_outcome(
    pool: &SqlitePool,
    job_id: i64,
    run_id: i64,
) -> Result<Option<String>> {
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM runs
         WHERE job_id = ? AND id < ? AND status IN ('passed','failed','timed_out','config_error')
         ORDER BY id DESC LIMIT 1",
    )
    .bind(job_id)
    .bind(run_id)
    .fetch_optional(pool)
    .await?;
    Ok(status)
}

/// The status of a run, or nothing if there is no such run.
pub async fn status(pool: &SqlitePool, run_id: i64) -> Result<Option<String>> {
    let status = sqlx::query_scalar!("SELECT status FROM runs WHERE id = ?", run_id)
        .fetch_optional(pool)
        .await?;
    Ok(status)
}

pub async fn request_cancel(pool: &SqlitePool, run_id: i64) -> Result<()> {
    sqlx::query!("UPDATE runs SET cancel_requested = 1 WHERE id = ?", run_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Marks queued runs that were asked to cancel as cancelled, so they never start.
pub async fn cancel_queued(pool: &SqlitePool) -> Result<()> {
    sqlx::query!(
        "UPDATE runs SET status = 'cancelled', finished_at = ?
         WHERE status = 'queued' AND cancel_requested = 1",
        now()
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Marks every run still `running` as interrupted, with `note` as its error. Used on startup, when
/// nothing is running, and at shutdown for runs that did not end in time.
pub async fn interrupt_running(pool: &SqlitePool, note: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE runs SET status = 'interrupted', error = ?, finished_at = ?
         WHERE status = 'running'",
        note,
        now()
    )
    .execute(pool)
    .await?;
    Ok(())
}
