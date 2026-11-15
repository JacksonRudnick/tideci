//! `tide serve`: opens the data folder and runs until it is asked to stop.

use std::error::Error;

use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};

use crate::config;
use crate::db;

pub fn run() -> Result<(), Box<dyn Error>> {
    Runtime::new()?.block_on(async {
        let data_dir = config::data_dir();
        config::create_layout(&data_dir)?;
        let _pool = db::open(&data_dir).await?;
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
        Ok(())
    })
}
