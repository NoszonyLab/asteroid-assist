//! `assistd`: Home Assistant's Assist on the watch, for the Assist app.

mod assist;
mod audio;
mod auth;
mod clock;
mod discover;
mod engine;
mod listener;
mod mp3;
mod net;
mod origin;
mod problem;
mod pulse;
mod service;
mod store;
mod system;
mod wifi;

#[cfg(test)]
mod bus_tests;

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context as _, Result};
use tokio::signal::unix::{SignalKind, signal};

/// The app has to be there by then, or nothing is recorded.
const WINDOW: Duration = Duration::from_secs(3);

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let directory = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")))
        .context("no place for files")?
        .join("assist");
    let limits = assist::Limits::default();
    let net = net::Net::new(limits.connect);
    let pulse = Arc::new(pulse::Pulse::default());
    let context = assist::Context {
        auth: Arc::new(auth::Auth::new(net.clone(), store::Store::new(directory))),
        net,
        recorder: pulse.clone(),
        player: pulse,
        limits,
    };
    let system = zbus::Connection::system().await.context("system bus")?;
    let watch = system::Watch::new(system.clone());
    let (engine, handle, state) = engine::Engine::new(context, watch, WINDOW);
    let session = service::serve(handle.clone(), state.clone())
        .await
        .context("session bus")?;
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(async move {
        engine.serve().await;
        Ok(())
    });
    tasks.spawn(service::announce(session.clone(), state));
    tasks.spawn(service::departures(session, handle.clone()));
    let (bus, engine) = (system.clone(), handle.clone());
    tasks.spawn(async move {
        system::display(bus, engine).await;
        Ok(())
    });
    tasks.spawn(async move {
        system::button(system, handle).await;
        Ok(())
    });
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::select! {
        _ = terminate.recv() => Ok(()),
        _ = interrupt.recv() => Ok(()),
        ended = tasks.join_next() => anyhow::bail!("a task of the daemon ended: {ended:?}"),
    }
}
