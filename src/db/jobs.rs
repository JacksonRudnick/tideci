//! Folders and jobs: creating them by UI path, and reading the whole tree.

use sqlx::{SqliteConnection, SqlitePool};

use super::{Result, now};

pub struct NewJob {
    pub repo_url: String,
    pub branch: String,
    pub file_path: String,
    pub timeout_secs: i64,
    pub pinned_commit: Option<String>,
    pub queue_cap: Option<i64>,
}

#[derive(Debug)]
pub struct FolderRow {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
}

#[derive(Debug)]
pub struct JobRow {
    pub id: i64,
    pub folder_id: Option<i64>,
    pub name: String,
    pub repo_url: String,
    pub branch: String,
    pub file_path: String,
    pub schedule: Option<String>,
    pub timeout_secs: i64,
    pub catch_up: bool,
    pub notify_on_failure: bool,
    pub pinned_commit: Option<String>,
    pub queue_cap: Option<i64>,
    pub last_config_error: Option<String>,
    pub next_due_at: Option<i64>,
}

fn check_queue_cap(cap: Option<i64>) -> Result<()> {
    if let Some(cap) = cap
        && cap < 1
    {
        return Err("Queue cap must be a whole number of at least 1, or empty.".into());
    }
    Ok(())
}

fn validate_name<'a>(raw: &'a str, kind: &str) -> Result<&'a str> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(format!("Enter a {kind} name.").into());
    }
    if name.contains('/') {
        return Err(format!("A {kind} name cannot contain `/`.").into());
    }
    if name == "." || name == ".." {
        return Err(format!("A {kind} name cannot be `.` or `..`.").into());
    }
    Ok(name)
}

/// Creates the job at `path` (like `sites/blog/game`), making any folders on the way that do not
/// exist. A name already used by a folder or job at the same level is refused.
pub async fn create_job(pool: &SqlitePool, path: &str, job: &NewJob) -> Result<i64> {
    check_queue_cap(job.queue_cap)?;
    let mut folders: Vec<&str> = path.split('/').collect();
    let name = folders.pop().unwrap_or_default();
    if name.is_empty()
        || folders.iter().any(|folder| folder.is_empty())
        || folders
            .iter()
            .chain(std::iter::once(&name))
            .any(|part| part.trim() != *part || *part == "." || *part == "..")
    {
        return Err(format!("`{path}` is not a job path, like `sites/blog/game`").into());
    }

    let mut tx = pool.begin().await?;
    let mut parent = None;
    for folder in folders {
        parent = Some(match find_folder(&mut tx, parent, folder).await? {
            Some(id) => id,
            None => {
                if find_job(&mut tx, parent, folder).await?.is_some() {
                    return Err(format!("`{folder}` is a job, not a folder, in `{path}`").into());
                }
                sqlx::query_scalar!(
                    "INSERT INTO folders (parent_id, name) VALUES (?, ?) RETURNING id",
                    parent,
                    folder
                )
                .fetch_one(&mut *tx)
                .await?
            }
        });
    }

    if find_folder(&mut tx, parent, name).await?.is_some() {
        return Err(format!("a folder named `{name}` already exists at `{path}`").into());
    }
    if find_job(&mut tx, parent, name).await?.is_some() {
        return Err(format!("a job named `{name}` already exists at `{path}`").into());
    }
    let id = sqlx::query_scalar!(
        "INSERT INTO jobs (folder_id, name, repo_url, branch, file_path, timeout_secs,
            pinned_commit, queue_cap, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        parent,
        name,
        job.repo_url,
        job.branch,
        job.file_path,
        job.timeout_secs,
        job.pinned_commit,
        job.queue_cap,
        now()
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// Creates a job directly in `folder_id`, refusing a name already used there by a folder or job.
pub async fn create_job_in_folder(
    pool: &SqlitePool,
    folder_id: Option<i64>,
    name: &str,
    job: &NewJob,
) -> Result<i64> {
    check_queue_cap(job.queue_cap)?;
    let name = validate_name(name, "job")?;
    let mut tx = pool.begin().await?;
    if let Some(folder) = folder_id {
        sqlx::query!("SELECT id FROM folders WHERE id = ?", folder)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or("That folder no longer exists.")?;
    }
    if find_folder(&mut tx, folder_id, name).await?.is_some() {
        return Err(format!("a folder named `{name}` already exists there").into());
    }
    if find_job(&mut tx, folder_id, name).await?.is_some() {
        return Err(format!("a job named `{name}` already exists there").into());
    }
    let id = sqlx::query_scalar!(
        "INSERT INTO jobs (folder_id, name, repo_url, branch, file_path, timeout_secs,
            pinned_commit, queue_cap, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        folder_id,
        name,
        job.repo_url,
        job.branch,
        job.file_path,
        job.timeout_secs,
        job.pinned_commit,
        job.queue_cap,
        now()
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

async fn find_folder(
    conn: &mut SqliteConnection,
    parent: Option<i64>,
    name: &str,
) -> Result<Option<i64>> {
    let id = sqlx::query_scalar!(
        "SELECT id AS \"id!\" FROM folders WHERE COALESCE(parent_id, 0) = COALESCE(?, 0) AND name = ?",
        parent,
        name
    )
    .fetch_optional(conn)
    .await?;
    Ok(id)
}

async fn find_job(
    conn: &mut SqliteConnection,
    folder: Option<i64>,
    name: &str,
) -> Result<Option<i64>> {
    let id = sqlx::query_scalar!(
        "SELECT id AS \"id!\" FROM jobs WHERE COALESCE(folder_id, 0) = COALESCE(?, 0) AND name = ?",
        folder,
        name
    )
    .fetch_optional(conn)
    .await?;
    Ok(id)
}

pub async fn folders(pool: &SqlitePool) -> Result<Vec<FolderRow>> {
    let rows = sqlx::query_as!(
        FolderRow,
        "SELECT id, parent_id, name FROM folders ORDER BY id"
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn folder(pool: &SqlitePool, id: i64) -> Result<Option<FolderRow>> {
    let row = sqlx::query_as!(
        FolderRow,
        "SELECT id, parent_id, name FROM folders WHERE id = ?",
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn jobs(pool: &SqlitePool) -> Result<Vec<JobRow>> {
    let rows = sqlx::query_as!(
        JobRow,
        "SELECT id, folder_id, name, repo_url, branch, file_path, schedule, timeout_secs,
            catch_up AS \"catch_up: bool\", notify_on_failure AS \"notify_on_failure: bool\",
            pinned_commit, queue_cap, last_config_error, next_due_at
         FROM jobs ORDER BY id"
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn job(pool: &SqlitePool, id: i64) -> Result<Option<JobRow>> {
    let row = sqlx::query_as!(
        JobRow,
        "SELECT id, folder_id, name, repo_url, branch, file_path, schedule, timeout_secs,
            catch_up AS \"catch_up: bool\", notify_on_failure AS \"notify_on_failure: bool\",
            pinned_commit, queue_cap, last_config_error, next_due_at
         FROM jobs WHERE id = ?",
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// The UI path of a folder, like `sites/blog`, and the names of all its ancestors.
pub fn folder_path(folders: &[FolderRow], id: i64) -> String {
    let mut parts = Vec::new();
    let mut current = Some(id);
    while let Some(id) = current {
        let Some(folder) = folders.iter().find(|f| f.id == id) else {
            break;
        };
        parts.push(folder.name.clone());
        current = folder.parent_id;
    }
    parts.reverse();
    parts.join(" / ")
}

pub async fn create_folder(pool: &SqlitePool, parent_id: Option<i64>, name: &str) -> Result<i64> {
    let name = validate_name(name, "folder")?;
    let mut tx = pool.begin().await?;
    if let Some(parent) = parent_id {
        sqlx::query!("SELECT id FROM folders WHERE id = ?", parent)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or("That parent folder no longer exists.")?;
    }
    check_sibling_name(&mut tx, parent_id, name, None).await?;
    let id = sqlx::query_scalar!(
        "INSERT INTO folders (parent_id, name) VALUES (?, ?) RETURNING id",
        parent_id,
        name
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

pub async fn update_folder(
    pool: &SqlitePool,
    id: i64,
    parent_id: Option<i64>,
    name: &str,
) -> Result<()> {
    let name = validate_name(name, "folder")?;
    let folders = folders(pool).await?;
    if !folders.iter().any(|f| f.id == id) {
        return Err("That folder no longer exists.".into());
    }
    if let Some(parent) = parent_id {
        if parent == id || is_descendant(&folders, parent, id) {
            return Err("A folder cannot be moved into itself or its own subfolder.".into());
        }
        if !folders.iter().any(|f| f.id == parent) {
            return Err("That parent folder no longer exists.".into());
        }
    }
    let mut tx = pool.begin().await?;
    check_sibling_name(&mut tx, parent_id, name, Some(id)).await?;
    sqlx::query!(
        "UPDATE folders SET parent_id = ?, name = ? WHERE id = ?",
        parent_id,
        name,
        id
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

fn is_descendant(folders: &[FolderRow], candidate: i64, of: i64) -> bool {
    let mut current = Some(candidate);
    while let Some(id) = current {
        if id == of {
            return true;
        }
        current = folders
            .iter()
            .find(|f| f.id == id)
            .and_then(|f| f.parent_id);
    }
    false
}

async fn check_sibling_name(
    conn: &mut SqliteConnection,
    parent: Option<i64>,
    name: &str,
    except_folder: Option<i64>,
) -> Result<()> {
    let folder = sqlx::query_scalar!(
        "SELECT id AS \"id!\" FROM folders
         WHERE COALESCE(parent_id, 0) = COALESCE(?, 0) AND name = ?",
        parent,
        name
    )
    .fetch_optional(&mut *conn)
    .await?;
    if folder.is_some_and(|id| Some(id) != except_folder) {
        return Err(format!("a folder named `{name}` already exists there").into());
    }
    if find_job(conn, parent, name).await?.is_some() {
        return Err(format!("a job named `{name}` already exists there").into());
    }
    Ok(())
}

/// Deletes a folder only when it has no jobs or subfolders.
pub async fn delete_folder(pool: &SqlitePool, id: i64) -> Result<()> {
    let mut tx = pool.begin().await?;
    let children: i64 = sqlx::query_scalar!(
        "SELECT (SELECT COUNT(*) FROM folders WHERE parent_id = ?) +
                (SELECT COUNT(*) FROM jobs WHERE folder_id = ?) AS \"n!\"",
        id,
        id
    )
    .fetch_one(&mut *tx)
    .await?;
    if children > 0 {
        return Err("A folder must be empty before it can be deleted.".into());
    }
    let deleted = sqlx::query!("DELETE FROM folders WHERE id = ?", id)
        .execute(&mut *tx)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err("That folder no longer exists.".into());
    }
    tx.commit().await?;
    Ok(())
}

pub struct JobOptions<'a> {
    pub schedule: Option<&'a str>,
    pub catch_up: bool,
    pub notify_on_failure: bool,
}

/// Updates a job's name, folder and settings. Refuses a sibling folder or job with the same name.
pub async fn update_job(
    pool: &SqlitePool,
    id: i64,
    folder_id: Option<i64>,
    name: &str,
    job: &NewJob,
    options: &JobOptions<'_>,
) -> Result<()> {
    check_queue_cap(job.queue_cap)?;
    let name = validate_name(name, "job")?;
    let tz = crate::scheduler::timezone(pool).await?;
    let mut tx = pool.begin().await?;
    sqlx::query!("UPDATE jobs SET name = name WHERE id = ?", id)
        .execute(&mut *tx)
        .await?;
    if let Some(folder) = folder_id {
        sqlx::query!("SELECT id FROM folders WHERE id = ?", folder)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or("That folder no longer exists.")?;
    }
    let folder_taken = sqlx::query_scalar!(
        "SELECT id AS \"id!\" FROM folders
         WHERE COALESCE(parent_id, 0) = COALESCE(?, 0) AND name = ?",
        folder_id,
        name
    )
    .fetch_optional(&mut *tx)
    .await?;
    if folder_taken.is_some() {
        return Err(format!("a folder named `{name}` already exists there").into());
    }
    let job_taken = sqlx::query_scalar!(
        "SELECT id AS \"id!\" FROM jobs
         WHERE COALESCE(folder_id, 0) = COALESCE(?, 0) AND name = ? AND id != ?",
        folder_id,
        name,
        id
    )
    .fetch_optional(&mut *tx)
    .await?;
    if job_taken.is_some() {
        return Err(format!("a job named `{name}` already exists there").into());
    }
    let existing = sqlx::query!("SELECT schedule, next_due_at FROM jobs WHERE id = ?", id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or("That job no longer exists.")?;
    let old_schedule = trimmed(existing.schedule.as_deref());
    let new_schedule = trimmed(options.schedule);
    let next_due = next_due_on_change(
        old_schedule,
        existing.next_due_at,
        new_schedule,
        chrono::Utc::now(),
        tz,
    )?;
    sqlx::query!(
        "UPDATE jobs SET folder_id = ?, name = ?, repo_url = ?, branch = ?, file_path = ?,
            schedule = ?, timeout_secs = ?, catch_up = ?, notify_on_failure = ?,
            pinned_commit = ?, queue_cap = ?, next_due_at = ?
         WHERE id = ?",
        folder_id,
        name,
        job.repo_url,
        job.branch,
        job.file_path,
        new_schedule,
        job.timeout_secs,
        options.catch_up,
        options.notify_on_failure,
        job.pinned_commit,
        job.queue_cap,
        next_due,
        id
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

fn trimmed(schedule: Option<&str>) -> Option<&str> {
    schedule.map(str::trim).filter(|s| !s.is_empty())
}

fn next_due_on_change(
    old_schedule: Option<&str>,
    old_due: Option<i64>,
    new_schedule: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
    tz: chrono_tz::Tz,
) -> Result<Option<i64>> {
    if trimmed(old_schedule) == trimmed(new_schedule) {
        return Ok(old_due);
    }
    let Some(schedule) = trimmed(new_schedule) else {
        return Ok(None);
    };
    let due = crate::scheduler::next_after(schedule, tz, now)?;
    Ok(Some(due.timestamp()))
}

/// Saves a job's schedule and catch-up flag as of `now`, updating its next due time when the
/// schedule changes.
pub async fn update_schedule(
    pool: &SqlitePool,
    id: i64,
    schedule: Option<&str>,
    catch_up: Option<bool>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    let tz = crate::scheduler::timezone(pool).await?;
    let existing = sqlx::query!(
        "SELECT schedule, next_due_at, catch_up AS \"catch_up: bool\" FROM jobs WHERE id = ?",
        id
    )
    .fetch_optional(pool)
    .await?
    .ok_or("That job no longer exists.")?;
    let old_schedule = trimmed(existing.schedule.as_deref());
    let new_schedule = trimmed(schedule);
    let next_due = next_due_on_change(old_schedule, existing.next_due_at, new_schedule, now, tz)?;
    sqlx::query!(
        "UPDATE jobs SET schedule = ?, catch_up = ?, next_due_at = ? WHERE id = ?",
        new_schedule,
        catch_up.unwrap_or(existing.catch_up),
        next_due,
        id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Sets a job's next scheduled time.
pub async fn set_next_due_at(pool: &SqlitePool, id: i64, due: Option<i64>) -> Result<()> {
    sqlx::query!("UPDATE jobs SET next_due_at = ? WHERE id = ?", due, id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Deletes a job, its runs and its settings. Refuses while a run is going, and leaves the caller
/// to remove `jobs/<id>/` after the database commit.
pub async fn delete_job(pool: &SqlitePool, id: i64) -> Result<()> {
    let mut tx = pool.begin().await?;
    // Take the write lock first, so the dispatcher cannot start a queued run of this job midway.
    sqlx::query!("UPDATE jobs SET name = name WHERE id = ?", id)
        .execute(&mut *tx)
        .await?;
    let running: i64 = sqlx::query_scalar!(
        "SELECT COUNT(*) AS \"n!\" FROM runs WHERE job_id = ? AND status = 'running'",
        id
    )
    .fetch_one(&mut *tx)
    .await?;
    if running > 0 {
        return Err("Stop the running job before deleting it.".into());
    }
    sqlx::query!(
        "DELETE FROM run_steps WHERE run_id IN (SELECT id FROM runs WHERE job_id = ?)",
        id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "DELETE FROM run_params WHERE run_id IN (SELECT id FROM runs WHERE job_id = ?)",
        id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM runs WHERE job_id = ?", id)
        .execute(&mut *tx)
        .await?;
    sqlx::query!("UPDATE jobs SET current_version_id = NULL WHERE id = ?", id)
        .execute(&mut *tx)
        .await?;
    sqlx::query!("DELETE FROM job_commits WHERE job_id = ?", id)
        .execute(&mut *tx)
        .await?;
    sqlx::query!("DELETE FROM job_file_versions WHERE job_id = ?", id)
        .execute(&mut *tx)
        .await?;
    sqlx::query!("DELETE FROM job_params WHERE job_id = ?", id)
        .execute(&mut *tx)
        .await?;
    sqlx::query!("DELETE FROM job_param_overrides WHERE job_id = ?", id)
        .execute(&mut *tx)
        .await?;
    sqlx::query!("DELETE FROM job_env WHERE job_id = ?", id)
        .execute(&mut *tx)
        .await?;
    let deleted = sqlx::query!("DELETE FROM jobs WHERE id = ?", id)
        .execute(&mut *tx)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err("That job no longer exists.".into());
    }
    tx.commit().await?;
    Ok(())
}

/// Every job with its UI path, like `sites/blog/game`.
pub async fn ui_paths(pool: &SqlitePool) -> Result<Vec<(String, JobRow)>> {
    let folders = folders(pool).await?;
    let jobs = jobs(pool).await?;
    let mut paths = Vec::new();
    for job in jobs {
        let mut path = job.name.clone();
        let mut parent = job.folder_id;
        while let Some(id) = parent {
            let folder = folders
                .iter()
                .find(|f| f.id == id)
                .ok_or("a job's folder is missing")?;
            path = format!("{}/{path}", folder.name);
            parent = folder.parent_id;
        }
        paths.push((path, job));
    }
    Ok(paths)
}

/// Saves a job file version unless its content is already saved, and records the commit it was
/// fetched at. With `current`, the version also becomes the job's current version, which the
/// fetch-failure fallback uses. Returns the version's ID.
pub async fn record_version(
    pool: &SqlitePool,
    job_id: i64,
    commit: &str,
    content_hash: &str,
    content: &str,
    current: bool,
) -> Result<i64> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        "INSERT INTO job_file_versions (job_id, commit_sha, content_hash, content, fetched_at)
         VALUES (?, ?, ?, ?, ?) ON CONFLICT (job_id, content_hash) DO NOTHING",
        job_id,
        commit,
        content_hash,
        content,
        now()
    )
    .execute(&mut *tx)
    .await?;
    let id = sqlx::query_scalar!(
        "SELECT id AS \"id!\" FROM job_file_versions WHERE job_id = ? AND content_hash = ?",
        job_id,
        content_hash
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO job_commits (job_id, commit_sha, version_id) VALUES (?, ?, ?)
         ON CONFLICT (job_id, commit_sha) DO NOTHING",
        job_id,
        commit,
        id
    )
    .execute(&mut *tx)
    .await?;
    if current {
        sqlx::query!(
            "UPDATE jobs SET current_version_id = ? WHERE id = ?",
            id,
            job_id
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(id)
}

/// Replaces the job's last good params (name and default, `None` for required).
pub async fn save_params(
    pool: &SqlitePool,
    job_id: i64,
    params: &[(String, Option<String>)],
) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query!("DELETE FROM job_params WHERE job_id = ?", job_id)
        .execute(&mut *tx)
        .await?;
    for (name, default) in params {
        sqlx::query!(
            "INSERT INTO job_params (job_id, name, default_value) VALUES (?, ?, ?)",
            job_id,
            name,
            default
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn set_config_error(pool: &SqlitePool, job_id: i64, error: Option<&str>) -> Result<()> {
    sqlx::query!(
        "UPDATE jobs SET last_config_error = ? WHERE id = ?",
        error,
        job_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// A job file version saved earlier, to fall back on when the fetch fails.
pub struct SavedVersion {
    pub id: i64,
    pub commit_sha: String,
    pub content_hash: String,
    pub content: String,
    pub fetched_at: i64,
}

/// The saved copy of the job file at `commit`, or of the job's current version when there is no
/// commit.
pub async fn saved_version(
    pool: &SqlitePool,
    job_id: i64,
    commit: Option<&str>,
) -> Result<Option<SavedVersion>> {
    let saved = match commit {
        Some(commit) => {
            sqlx::query_as!(
                SavedVersion,
                "SELECT v.id, c.commit_sha, v.content_hash, v.content, v.fetched_at
                 FROM job_commits c JOIN job_file_versions v ON v.id = c.version_id
                 WHERE c.job_id = ? AND c.commit_sha = ?",
                job_id,
                commit
            )
            .fetch_optional(pool)
            .await?
        }
        None => {
            sqlx::query_as!(
                SavedVersion,
                "SELECT v.id, v.commit_sha, v.content_hash, v.content, v.fetched_at
                 FROM jobs j JOIN job_file_versions v ON v.id = j.current_version_id
                 WHERE j.id = ?",
                job_id
            )
            .fetch_optional(pool)
            .await?
        }
    };
    Ok(saved)
}

#[derive(Debug)]
pub struct VersionRow {
    pub id: i64,
    pub commit_sha: String,
    pub content_hash: String,
    pub fetched_at: i64,
}

pub async fn versions(pool: &SqlitePool, job_id: i64) -> Result<Vec<VersionRow>> {
    let rows = sqlx::query_as!(
        VersionRow,
        "SELECT id, commit_sha, content_hash, fetched_at FROM job_file_versions
         WHERE job_id = ? ORDER BY id",
        job_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug)]
pub struct ParamDef {
    pub name: String,
    pub default_value: Option<String>,
}

/// The last good params of a job file, used by the job and Run job pages.
pub async fn param_defs(pool: &SqlitePool, job_id: i64) -> Result<Vec<ParamDef>> {
    let rows = sqlx::query_as!(
        ParamDef,
        "SELECT name, default_value FROM job_params WHERE job_id = ? ORDER BY name",
        job_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug)]
pub struct EnvRow {
    pub key: String,
    pub value: String,
    pub is_secret: bool,
}

#[derive(Debug)]
pub struct OverrideRow {
    pub name: String,
    pub value: String,
    pub is_secret: bool,
}

/// Saves an env var for the job's commands, replacing any with the same key.
pub async fn add_env(pool: &SqlitePool, job_id: i64, env: &EnvRow) -> Result<()> {
    sqlx::query!(
        "INSERT OR REPLACE INTO job_env (job_id, key, value, is_secret) VALUES (?, ?, ?, ?)",
        job_id,
        env.key,
        env.value,
        env.is_secret
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Saves a param override, replacing any with the same name.
pub async fn add_override(pool: &SqlitePool, job_id: i64, o: &OverrideRow) -> Result<()> {
    sqlx::query!(
        "INSERT OR REPLACE INTO job_param_overrides (job_id, name, value, is_secret)
         VALUES (?, ?, ?, ?)",
        job_id,
        o.name,
        o.value,
        o.is_secret
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn env(pool: &SqlitePool, job_id: i64) -> Result<Vec<EnvRow>> {
    let rows = sqlx::query_as!(
        EnvRow,
        "SELECT key, value, is_secret AS \"is_secret: bool\" FROM job_env WHERE job_id = ?
         ORDER BY key",
        job_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn overrides(pool: &SqlitePool, job_id: i64) -> Result<Vec<OverrideRow>> {
    let rows = sqlx::query_as!(
        OverrideRow,
        "SELECT name, value, is_secret AS \"is_secret: bool\" FROM job_param_overrides
         WHERE job_id = ? ORDER BY name",
        job_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn remove_env(pool: &SqlitePool, job_id: i64, key: &str) -> Result<()> {
    sqlx::query!(
        "DELETE FROM job_env WHERE job_id = ? AND key = ?",
        job_id,
        key
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn remove_override(pool: &SqlitePool, job_id: i64, name: &str) -> Result<()> {
    sqlx::query!(
        "DELETE FROM job_param_overrides WHERE job_id = ? AND name = ?",
        job_id,
        name
    )
    .execute(pool)
    .await?;
    Ok(())
}
