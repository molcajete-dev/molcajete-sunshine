mod config;
mod http_client;
mod manifest;
mod server;
mod session;
mod sunshine;
mod webrtc_bridge;
mod ws;

use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::EnvFilter;

use crate::config::{CliArgs, Config};
use crate::server::{AppState, build_router};
use crate::webrtc_bridge::WebRtcContext;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let args = CliArgs::parse();
    let cfg = Config::from_args(args)?;

    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(&cfg.log_level));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let webrtc = WebRtcContext::init(&cfg).await?;
    let state = AppState::new(cfg.shared_secret.clone(), webrtc);

    spawn_reaper(Arc::clone(&state));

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
