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
    pub folder_id: Option<i64>,
    pub name: String,
    pub repo_url: String,
    pub branch: String,
    pub file_path: String,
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
        "SELECT folder_id, name, repo_url, branch, file_path FROM jobs ORDER BY id"
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
