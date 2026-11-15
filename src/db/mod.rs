//! The SQLite database. WAL mode lets `tide serve` and `tide dev` use it at the same time, and the
//! migrations run on every start.

pub mod jobs;
pub mod runs;
pub mod settings;

use std::error::Error;
use std::path::Path;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

/// Runs that may run at once, unless the `max_concurrent` setting says otherwise.
pub const DEFAULT_MAX_CONCURRENT: i64 = 2;

/// Errors that can be shown to a person as they are.
pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Opens `tideci.db` in the data folder, creating it if needed, and migrates it.
pub async fn open(data_dir: &Path) -> Result<SqlitePool> {
    let options = SqliteConnectOptions::new()
        .filename(data_dir.join("tideci.db"))
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new().connect_with(options).await?;
    sqlx::migrate!("src/db/migrations").run(&pool).await?;
    Ok(pool)
}

/// The current time in Unix seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
