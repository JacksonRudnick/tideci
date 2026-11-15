//! Runs: queuing them, the dispatcher's claims, and what a run records as it goes.

use sqlx::SqlitePool;

use super::{Result, now};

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

/// Queues a run of a job, numbering it from the job's own counter. `version` is a commit to run
/// once, instead of the job's current one. Returns the run's ID and number.
pub async fn enqueue(pool: &SqlitePool, job_id: i64, version: Option<&str>) -> Result<(i64, i64)> {
    let detail = version.map(|commit| serde_json::json!({ "version": commit }).to_string());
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

/// Queued runs as (run ID, job ID), oldest first.
pub async fn queued(pool: &SqlitePool) -> Result<Vec<(i64, i64)>> {
    let rows = sqlx::query!("SELECT id, job_id FROM runs WHERE status = 'queued' ORDER BY id")
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().map(|row| (row.id, row.job_id)).collect())
}

/// The jobs that have a run in progress.
pub async fn busy_jobs(pool: &SqlitePool) -> Result<Vec<i64>> {
    let ids = sqlx::query_scalar!("SELECT DISTINCT job_id FROM runs WHERE status = 'running'")
        .fetch_all(pool)
        .await?;
    Ok(ids)
}

/// Marks a queued run as running, so only one dispatcher pass starts it. Returns the job, its run
/// number and the commit the run asked for, or nothing if the run was no longer queued.
pub async fn claim(pool: &SqlitePool, run_id: i64) -> Result<Option<(i64, i64, Option<String>)>> {
    let claimed = sqlx::query!(
        "UPDATE runs SET status = 'running', started_at = ?
         WHERE id = ? AND status = 'queued' RETURNING job_id, number, trigger_detail",
        now(),
        run_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(claimed.map(|row| {
        let version = row
            .trigger_detail
            .as_deref()
            .and_then(|detail| serde_json::from_str::<serde_json::Value>(detail).ok())
            .and_then(|detail| detail["version"].as_str().map(str::to_string));
        (row.job_id, row.number, version)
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

/// Ends a run with its final status. `error` explains a run that failed before its steps.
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
