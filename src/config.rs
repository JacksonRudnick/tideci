//! Where tideci keeps its data: the data folder, and the folders that exist before any job does.

use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The data folder: `TIDE_DATA_DIR`, else `/data`.
pub fn data_dir() -> PathBuf {
    std::env::var_os("TIDE_DATA_DIR").map_or_else(|| PathBuf::from("/data"), PathBuf::from)
}

pub fn listen(data_dir: &Path) -> Result<String, String> {
    match std::env::var("TIDE_LISTEN") {
        Ok(value) => Ok(value),
        Err(std::env::VarError::NotPresent) => Ok(file_config(data_dir)?
            .listen
            .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 8080)).to_string())),
        Err(e) => Err(format!("invalid TIDE_LISTEN: {e}")),
    }
}

pub fn trust_proxy(data_dir: &Path) -> Result<bool, String> {
    match std::env::var("TIDE_TRUST_PROXY") {
        Ok(value) if value == "true" => Ok(true),
        Ok(value) if value == "false" => Ok(false),
        Ok(_) => Err("TIDE_TRUST_PROXY must be true or false".into()),
        Err(std::env::VarError::NotPresent) => {
            Ok(file_config(data_dir)?.trust_proxy.unwrap_or(false))
        }
        Err(e) => Err(format!("invalid TIDE_TRUST_PROXY: {e}")),
    }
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
    listen: Option<String>,
    trust_proxy: Option<bool>,
}

fn file_config(data_dir: &Path) -> Result<FileConfig, String> {
    let path = data_dir.join("tideci.toml");
    match fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(FileConfig::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The most scheduled runs that may queue per job: the job's own cap, else `TIDE_QUEUE_CAP`, else
/// `queue_cap` in `tideci.toml`, else 10.
pub fn queue_cap(data_dir: &Path, job_cap: Option<i64>) -> Result<i64, String> {
    if let Some(cap) = job_cap {
        return check_cap(cap, "The job's queue cap");
    }
    if let Some(value) = std::env::var_os("TIDE_QUEUE_CAP") {
        let value = value.to_string_lossy();
        let cap = value
            .parse()
            .map_err(|_| format!("TIDE_QUEUE_CAP must be a whole number, not `{value}`"))?;
        return check_cap(cap, "TIDE_QUEUE_CAP");
    }
    let cap = file_config(data_dir)?.queue_cap.unwrap_or(10);
    check_cap(cap, "queue_cap in tideci.toml")
}

fn check_cap(cap: i64, source: &str) -> Result<i64, String> {
    if cap < 1 {
        return Err(format!("{source} must be at least 1, not {cap}"));
    }
    Ok(cap)
}
