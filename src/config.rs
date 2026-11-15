//! Where tideci keeps its data: the data folder, and the folders that exist before any job does.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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
