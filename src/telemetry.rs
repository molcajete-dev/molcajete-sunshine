//! Observability for `molcajete-sunshine`: JSON logs, Prometheus metrics,
//! and pprof CPU profiling.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::Context as _;
use axum::Router;
use axum::http::header;
use axum::routing::get;
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use tracing::info;

const LATENCY_BUCKETS: &[f64] = &[
    0.000_25, 0.0005, 0.001, 0.002, 0.004, 0.008, 0.016, 0.033, 0.066, 0.1, 0.25, 0.5, 1.0, 2.5,
    5.0, 10.0,
];
const INTERVAL_BUCKETS: &[f64] = &[
    0.005, 0.01, 0.014, 0.02, 0.025, 0.03, 0.04, 0.05, 0.06, 0.075, 0.1, 0.15, 0.25, 0.5, 1.0,
];
const DURATION_BUCKETS: &[f64] = &[
    1.0, 10.0, 60.0, 300.0, 900.0, 1800.0, 3600.0, 7200.0, 14400.0, 28800.0,
];
const SIZE_BUCKETS: &[f64] = &[
    256.0,
    1024.0,
    4096.0,
    16384.0,
    65536.0,
    262_144.0,
    1_048_576.0,
    4_194_304.0,
    16_777_216.0,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Text,
    Json,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TelemetryConfig {
    pub log_format: LogFormat,
    pub telemetry_listen: Option<SocketAddr>,
    pub profiling: bool,
}

/// Installs the global tracing subscriber (`RUST_LOG` overrides `default_filter`).
pub fn init_logging(format: LogFormat, default_filter: &str) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| default_filter.into());
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    match format {
        LogFormat::Text => builder.init(),
        LogFormat::Json => builder
            .json()
            .flatten_event(true)
            .with_current_span(true)
            .with_span_list(false)
            .init(),
    }
}

/// Starts the telemetry HTTP listener if configured. Must be called from a
/// tokio runtime before metrics are recorded.
pub async fn start(config: &TelemetryConfig, service: &'static str) -> anyhow::Result<bool> {
    let Some(listen) = config.telemetry_listen else {
        if config.profiling {
            tracing::warn!("--profiling has no effect without --telemetry-listen");
        }
        return Ok(false);
    };

    let handle = install_recorder()?;
    metrics::gauge!(
        "molcajete_build_info",
        "service" => service,
        "version" => env!("CARGO_PKG_VERSION"),
    )
    .set(1.0);

    let mut app = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route(
            "/metrics",
            get(move || {
                let handle = handle.clone();
                async move {
                    (
                        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
                        handle.render(),
                    )
                }
            }),
        );
    if config.profiling {
        app = profiling::routes(app)?;
    }

    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding telemetry listener {listen}"))?;
    info!(%listen, profiling = config.profiling, "telemetry listening");
    tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, app).await {
            tracing::error!(error = %err, "telemetry listener failed");
        }
    });
    Ok(true)
}

fn builder() -> anyhow::Result<PrometheusBuilder> {
    Ok(PrometheusBuilder::new()
        .set_buckets(LATENCY_BUCKETS)?
        .set_buckets_for_metric(
            Matcher::Suffix("_duration_seconds".into()),
            DURATION_BUCKETS,
        )?
        .set_buckets_for_metric(
            Matcher::Suffix("_interval_seconds".into()),
            INTERVAL_BUCKETS,
        )?
        .set_buckets_for_metric(Matcher::Suffix("_bytes".into()), SIZE_BUCKETS)?)
}

fn install_recorder() -> anyhow::Result<PrometheusHandle> {
    let handle = builder()?.install_recorder()?;
    let upkeep = handle.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tick.tick().await;
            upkeep.run_upkeep();
        }
    });
    Ok(handle)
}

#[cfg(all(feature = "profiling", unix))]
mod profiling {
    use std::sync::Mutex;
    use std::time::Duration;

    use axum::Router;
    use axum::extract::Query;
    use axum::http::{StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use pprof::protos::Message as _;
    use serde::Deserialize;

    static ACTIVE: Mutex<()> = Mutex::new(());
    const MAX_SECONDS: u64 = 300;

    #[derive(Deserialize)]
    pub(super) struct ProfileQuery {
        seconds: Option<u64>,
        frequency: Option<i32>,
    }

    pub(super) fn routes(app: Router) -> anyhow::Result<Router> {
        Ok(app
            .route("/debug/pprof/profile", get(|q| serve(q, Format::Pprof)))
            .route(
                "/debug/pprof/flamegraph",
                get(|q| serve(q, Format::Flamegraph)),
            ))
    }

    #[derive(Clone, Copy)]
    enum Format {
        Pprof,
        Flamegraph,
    }

    async fn serve(Query(q): Query<ProfileQuery>, format: Format) -> Response {
        let seconds = q.seconds.unwrap_or(10).clamp(1, MAX_SECONDS);
        let frequency = q.frequency.unwrap_or(99).clamp(1, 1000);
        let result = tokio::task::spawn_blocking(move || {
            collect(Duration::from_secs(seconds), frequency, format)
        })
        .await;
        match result {
            Ok(Ok(Some((content_type, body)))) => {
                ([(header::CONTENT_TYPE, content_type)], body).into_response()
            }
            Ok(Ok(None)) => {
                (StatusCode::CONFLICT, "another profile is being collected").into_response()
            }
            Ok(Err(err)) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}")).into_response(),
            Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
        }
    }

    fn collect(
        duration: Duration,
        frequency: i32,
        format: Format,
    ) -> anyhow::Result<Option<(&'static str, Vec<u8>)>> {
        let Ok(_active) = ACTIVE.try_lock() else {
            return Ok(None);
        };
        let guard = pprof::ProfilerGuardBuilder::default()
            .frequency(frequency)
            .blocklist(&["libc", "libgcc", "pthread", "vdso"])
            .build()?;
        std::thread::sleep(duration);
        let report = guard.report().build()?;
        drop(guard);
        Ok(Some(match format {
            Format::Pprof => ("application/octet-stream", report.pprof()?.encode_to_vec()),
            Format::Flamegraph => {
                let mut svg = Vec::new();
                report.flamegraph(&mut svg)?;
                ("image/svg+xml", svg)
            }
        }))
    }
}

#[cfg(not(all(feature = "profiling", unix)))]
mod profiling {
    pub(super) fn routes(_app: axum::Router) -> anyhow::Result<axum::Router> {
        if cfg!(unix) {
            anyhow::bail!("--profiling needs a build with the `profiling` feature")
        }
        anyhow::bail!("--profiling is only available on Unix")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde::Deserialize as _;
    use serde::de::IntoDeserializer;

    fn render(names: &[&'static str], val: f64) -> String {
        let recorder = builder().unwrap().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            for name in names {
                metrics::histogram!(*name).record(val);
            }
        });
        handle.render()
    }

    #[test]
    fn interval_histograms_get_interval_buckets() {
        let name = "molcajete_sunshine_frame_interval_seconds";
        let out = render(&[name], 0.03);
        assert!(
            out.contains(&format!("{name}_bucket{{le=\"0.02\"}} 0")),
            "{out}"
        );
        assert!(
            out.contains(&format!("{name}_bucket{{le=\"0.04\"}} 1")),
            "{out}"
        );
        assert!(
            !out.contains(&format!("{name}_bucket{{le=\"0.033\"}}")),
            "{out}"
        );
    }

    #[test]
    fn size_histograms_get_size_buckets() {
        let name = "molcajete_sunshine_video_frame_bytes";
        let out = render(&[name], 5000.0);
        assert!(
            out.contains(&format!("{name}_bucket{{le=\"4096\"}} 0")),
            "{out}"
        );
        assert!(
            out.contains(&format!("{name}_bucket{{le=\"16384\"}} 1")),
            "{out}"
        );
    }

    #[test]
    fn log_format_deserializes_lowercase() {
        let text = LogFormat::deserialize(
            IntoDeserializer::<serde::de::value::Error>::into_deserializer("text"),
        )
        .unwrap();
        let json = LogFormat::deserialize(
            IntoDeserializer::<serde::de::value::Error>::into_deserializer("json"),
        )
        .unwrap();
        assert_eq!(text, LogFormat::Text);
        assert_eq!(json, LogFormat::Json);
    }
}
