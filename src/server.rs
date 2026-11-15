//! `tide serve`: opens the data folder, then runs the dispatcher until it is asked to stop.

use std::error::Error;

use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};

use crate::config;
use crate::db;
use crate::dispatcher;
use crate::ssh;

pub fn run() -> Result<(), Box<dyn Error>> {
    Runtime::new()?.block_on(async {
        let data_dir = config::data_dir();
        config::create_layout(&data_dir)?;
        let pool = db::open(&data_dir).await?;
        ssh::prepare(&data_dir)?;
        ssh::store_builtin_hosts(&pool).await?;
        let mut terminate = signal(SignalKind::terminate())?;
        let shutdown = async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
        };
        dispatcher::run(pool, data_dir, shutdown).await;
        Ok(())
    })
}
