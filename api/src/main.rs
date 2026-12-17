//! Independent REST adapter; delivery state never owns business truth.
mod auth;
mod catalog;
mod catalog_claims;
mod catalog_metadata;
mod chain;
mod creation_metadata;
mod disputes;
mod evidence;
mod http;
mod notifications;
mod operations;
mod platform;
mod profiles;
mod project_briefs;
mod project_content;
mod project_participants;
mod proposal_metadata;
mod proposal_reviews;
mod reason_metadata;
mod state;
mod submission_comments;
mod submission_presentations;
mod tasks;
mod top_ups;

use state::{App, Config, Error};
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, task::JoinSet};

#[tokio::main]
async fn main() -> Result<(), Error> {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .try_init()
        .map_err(|_| Error::Internal)?;
    if log::set_logger(&LogRecords).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    } else {
        tracing::warn!("another logger takes the records of crates that use `log`");
    }
    let config = tokio::task::spawn_blocking(Config::from_env).await??;
    let bind_addr = config.bind_addr.clone();
    let app = Arc::new(App::new(config).await?);
    if std::env::args().len() != 1 {
        return Err(Error::Config);
    }
    tasks::state::initialize_empty(&app).await?;
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    let (stop, stopping) = watch::channel(false);
    let mut tasks = JoinSet::new();
    tasks.spawn(operations::run(app.clone(), stopping.clone()));
    tasks.spawn(notifications::run(app.clone(), stopping.clone()));
    // The fork's clock moves only when asked: keep it on the wall clock, so
    // that sessions end and weeks turn while nothing is submitted.
    let mut ticker = stopping.clone();
    let ticking = app.clone();
    tasks.spawn(async move {
        loop {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(30)) => {}
                _ = ticker.changed() => return Ok(()),
            }
            auth::passkeys::chain::purge(&ticking);
            if let Err(error) = ticking.chain.tick().await {
                tracing::warn!(%error, "the fork's clock was not moved");
            }
            if let Err(error) = top_ups::deliver_paid(&ticking).await {
                tracing::warn!(%error, "paid top-ups were not delivered");
            }
        }
    });
    let watching = app.chain.clone();
    let watcher = stopping.clone();
    tasks.spawn(async move { watching.watch(Duration::from_secs(1), watcher).await });
    let mut server_stop = stopping;
    tasks.spawn(async move {
        axum::serve(listener, http::router(app))
            .with_graceful_shutdown(async move {
                if !*server_stop.borrow() {
                    let _ = server_stop.changed().await;
                }
            })
            .await
            .map_err(Error::from)
    });
    let outcome = tokio::select! {
        signal = shutdown() => signal,
        result = tasks.join_next() => match result {
            Some(Ok(result)) => result,
            Some(Err(error)) => Err(Error::from(error)),
            None => Err(Error::Internal),
        },
    };
    stop.send(true).map_err(|_| Error::Internal)?;
    // Idle SSE clients cannot hold shutdown forever.
    let drain = async {
        while let Some(result) = tasks.join_next().await {
            result??;
        }
        Ok::<_, Error>(())
    };
    if let Ok(result) = tokio::time::timeout(Duration::from_secs(10), drain).await {
        result?;
    } else {
        tasks.abort_all();
        while let Some(result) = tasks.join_next().await {
            if let Err(error) = result
                && !error.is_cancelled()
            {
                return Err(error.into());
            }
        }
    }
    outcome
}

/// Prints the records of crates that log through `log` with the rest: the
/// fork's and the Kreivo runtime's on it (target `runtime`) from info, every
/// other crate's (the chain SDK's, the database driver's...) from warn: the
/// SDK logs each request to a node at info.
struct LogRecords;

impl log::Log for LogRecords {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        let target = metadata.target();
        let fork = target == "runtime" || target.starts_with("sube_fork");
        metadata.level()
            <= if fork {
                log::Level::Info
            } else {
                log::Level::Warn
            }
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let (from, message) = (record.target(), record.args());
        match record.level() {
            log::Level::Error => tracing::error!(from, "{message}"),
            log::Level::Warn => tracing::warn!(from, "{message}"),
            log::Level::Info => tracing::info!(from, "{message}"),
            log::Level::Debug | log::Level::Trace => {}
        }
    }

    fn flush(&self) {}
}

async fn shutdown() -> Result<(), Error> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result.map_err(Error::from),
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await.map_err(Error::from)
}

#[cfg(test)]
mod route_tests;
#[cfg(test)]
mod tests;
