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
    pub timeout_secs: i64,
    pub pinned_commit: Option<String>,
    pub queue_cap: Option<i64>,
}

/// Creates the job at `path` (like `sites/blog/game`), making any folders on the way that do not
/// exist. A name already used by a folder or job at the same level is refused.
pub async fn create_job(pool: &SqlitePool, path: &str, job: &NewJob) -> Result<i64> {
    let mut folders: Vec<&str> = path.split('/').collect();
    let name = folders.pop().unwrap_or_default();
    if name.is_empty() || folders.iter().any(|folder| folder.is_empty()) {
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

pub async fn jobs(pool: &SqlitePool) -> Result<Vec<JobRow>> {
    let rows = sqlx::query_as!(
        JobRow,
        "SELECT id, folder_id, name, repo_url, branch, file_path, timeout_secs, pinned_commit, queue_cap
         FROM jobs ORDER BY id"
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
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
                "SELECT v.id, c.commit_sha, v.content_hash, v.content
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
                "SELECT v.id, v.commit_sha, v.content_hash, v.content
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
