//! Where tideci keeps its data: the data folder, and the folders that exist before any job does.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The data folder: `TIDE_DATA_DIR`, else `/data`.
pub fn data_dir() -> PathBuf {
    std::env::var_os("TIDE_DATA_DIR").map_or_else(|| PathBuf::from("/data"), PathBuf::from)
}

/// Creates the folders of design §3.1 that the data folder needs before any job exists.
pub fn create_layout(data_dir: &Path) -> io::Result<()> {
    for folder in ["jobs", "ssh"] {
        fs::create_dir_all(data_dir.join(folder))?;
    }
    Ok(())
}

/// The settings `tideci.toml` may hold in the data folder. Env vars win over it.
#[derive(Deserialize, Default)]
struct FileConfig {
    queue_cap: Option<i64>,
}

/// The most scheduled runs that may queue per job: the job's own cap, else `TIDE_QUEUE_CAP`, else
/// `queue_cap` in `tideci.toml`, else 10.
pub fn queue_cap(data_dir: &Path, job_cap: Option<i64>) -> Result<i64, String> {
    if let Some(cap) = job_cap {
        return Ok(cap);
    }
    if let Some(value) = std::env::var_os("TIDE_QUEUE_CAP") {
        let value = value.to_string_lossy();
        return value
            .parse()
            .map_err(|_| format!("TIDE_QUEUE_CAP must be a whole number, not `{value}`"));
    }
    let path = data_dir.join("tideci.toml");
    let file = match fs::read_to_string(&path) {
        Ok(text) => {
            toml::from_str::<FileConfig>(&text).map_err(|e| format!("{}: {e}", path.display()))?
        }
        Err(_) => FileConfig::default(),
    };
    Ok(file.queue_cap.unwrap_or(10))
}
