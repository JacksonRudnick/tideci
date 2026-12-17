//! `tide serve`: opens the data folder, then serves the web UI and runs the dispatcher until asked to stop.

use std::error::Error;
use std::future::{Future, IntoFuture};
use std::time::Duration;

use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};

use crate::config;
use crate::db;
use crate::dispatcher;
use crate::logs;
use crate::scheduler;
use crate::ssh;
use crate::web;

pub fn run() -> Result<(), Box<dyn Error>> {
    Runtime::new()?.block_on(async {
        let mut terminate = signal(SignalKind::terminate())?;
        let data_dir = config::data_dir();
        config::create_layout(&data_dir)?;
        config::queue_cap(&data_dir, None)?;
        let pool = db::open(&data_dir).await?;
        ssh::prepare(&data_dir)?;
        ssh::store_builtin_hosts(&pool).await?;
        let listener = tokio::net::TcpListener::bind(config::listen(&data_dir)?).await?;
        let logs = logs::Registry::default();
        let router = web::router(
            pool.clone(),
            config::trust_proxy(&data_dir)?,
            data_dir.clone(),
            logs.clone(),
        )
        .await?;
        println!("Web UI listening on http://{}", listener.local_addr()?);
        let (stop, mut web_stop) = tokio::sync::watch::channel(false);
        let mut dispatcher_stop = stop.subscribe();
        let mut scheduler_stop = stop.subscribe();
        let web = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = web_stop.changed().await;
        })
        .into_future();
        let dispatch = dispatcher::run(pool.clone(), data_dir.clone(), logs, async move {
            let _ = dispatcher_stop.changed().await;
        });
        let schedule = scheduler::run(pool, data_dir, async move {
            let _ = scheduler_stop.changed().await;
        });
        tokio::pin!(web, dispatch, schedule);
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
            _ = &mut dispatch => {
                let _ = stop.send(true);
                wait_for_web(web).await?;
                return Err("dispatcher stopped unexpectedly".into());
            }
            _ = &mut schedule => {
                let _ = stop.send(true);
                wait_for_web(web).await?;
                return Err("scheduler stopped unexpectedly".into());
            }
            result = &mut web => {
                let _ = stop.send(true);
                dispatch.await;
                schedule.await;
                result?;
                return Err("web server stopped unexpectedly".into());
            }
        }
        let _ = stop.send(true);
        tokio::join!(wait_for_web(web), dispatch, schedule).0?;
        Ok(())
    })
}

async fn wait_for_web(web: impl Future<Output = std::io::Result<()>>) -> std::io::Result<()> {
    match tokio::time::timeout(Duration::from_secs(5), web).await {
        Ok(result) => result,
        Err(_) => {
            eprintln!("web shutdown timed out; closing remaining connections");
            Ok(())
        }
    }
}
