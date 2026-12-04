mod config;
mod http_client;
mod manifest;
mod server;
mod session;
mod sunshine;
mod telemetry;
mod webrtc_bridge;
mod ws;

use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use tokio::net::TcpListener;
use tracing::{error, info, warn};

use crate::config::{CliArgs, Config};
use crate::server::{AppState, build_router};
use crate::webrtc_bridge::WebRtcContext;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let args = CliArgs::parse();
    let (cfg, loaded_from) = Config::load(&args)?;

    telemetry::init_logging(cfg.log_format, &cfg.log_level);
    match &loaded_from {
        Some(path) => info!(path = %path.display(), "loaded configuration"),
        None => info!("no sunshine.toml found, using defaults"),
    }
    let telemetry_handle = telemetry::start(&cfg.telemetry(), "sunshine").await?;
    metrics::gauge!("molcajete_sunshine_sessions_active").set(0.0);

    let webrtc = WebRtcContext::init(&cfg).await?;
    let state = AppState::new(cfg.shared_secret.clone(), webrtc);

    spawn_reaper(Arc::clone(&state));

    let mut reload = telemetry::reload_signal();
    let reload_args = args.clone();
    let reload_startup = cfg.clone();
    let reload_telemetry = telemetry_handle.clone();
    let reload_task = tokio::spawn(async move {
        while reload.changed().await.is_ok() {
            match Config::load(&reload_args) {
                Ok((next, _)) => {
                    let changed = reload_startup.restart_required_changes(&next);
                    if !changed.is_empty() {
                        warn!(
                            settings = ?changed,
                            "some changed settings require a restart to take effect"
                        );
                    }
                    if let Err(err) = reload_telemetry.set_profiling(next.profiling) {
                        warn!(error = %err, "failed to toggle profiling on reload");
                    }
                    info!(
                        profiling = reload_telemetry.profiling_enabled(),
                        "reloaded configuration"
                    );
                }
                Err(err) => {
                    error!(error = %err, "configuration reload failed; keeping current settings");
                }
            }
        }
    });

    let webrtc_mode = match cfg.webrtc_udp_port {
        None => "ephemeral".to_string(),
        Some(0) => "disabled".to_string(),
        Some(port) => port.to_string(),
    };
    let listener = TcpListener::bind(cfg.listen).await?;
    info!(
        listen = %cfg.listen,
        auth = cfg.shared_secret.is_some(),
        webrtc_udp_port = %webrtc_mode,
        "molcajete-sunshine plugin listening"
    );

    axum::serve(listener, build_router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    reload_task.abort();

    Ok(())
}

fn spawn_reaper(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            state.sessions.reap_expired().await;
            state.pair_jobs.reap_expired().await;
        }
    });
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    info!("shutting down molcajete-sunshine");
}
