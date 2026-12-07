use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use clap::Parser;
use serde::Deserialize;

use crate::telemetry::{LogFormat, TelemetryConfig};

const DEFAULT_LISTEN: &str = "0.0.0.0:4830";
const DEFAULT_STUN_SERVER: &str = "stun:stun.l.google.com:19302";
const DEFAULT_LOG_LEVEL: &str = "info";
const DEFAULT_CONFIG_FILE: &str = "sunshine.toml";

/// Command-line and environment configuration for `molcajete-sunshine`.
///
/// Every option except `--config` is optional so `clap` preserves whether it
/// was supplied by flag/env versus left unset to fall back to `sunshine.toml`
/// and then the built-in default (`flag > env > file > default`).
#[derive(Debug, Clone, Parser)]
#[command(name = "molcajete-sunshine", version, about)]
pub struct CliArgs {
    /// Path to the TOML configuration file (defaults to `sunshine.toml` if present).
    #[arg(short, long, env = "MOLCAJETE_SUNSHINE_CONFIG")]
    pub config: Option<PathBuf>,

    /// TCP bind address for HTTP, manifest, internal gateway API, WS, and client assets.
    #[arg(long, env = "MOLCAJETE_SUNSHINE_LISTEN")]
    pub listen: Option<SocketAddr>,

    /// Bearer shared secret expected from molcajete-gateway on /manifest.json and /internal/*.
    #[arg(long, env = "MOLCAJETE_SUNSHINE_SHARED_SECRET")]
    pub shared_secret: Option<String>,

    /// Path to file containing the trimmed shared secret.
    #[arg(long, env = "MOLCAJETE_SUNSHINE_SHARED_SECRET_FILE")]
    pub shared_secret_file: Option<PathBuf>,

    /// Single UDP port used to multiplex all WebRTC connections (unset uses ephemeral
    /// per-interface UDP sockets; 0 disables WebRTC and forces WS).
    #[arg(long, env = "MOLCAJETE_SUNSHINE_WEBRTC_UDP_PORT")]
    pub webrtc_udp_port: Option<u16>,

    /// Optional public IPv4/IPv6 advertised as 1:1 NAT WebRTC host candidate.
    #[arg(long, env = "MOLCAJETE_SUNSHINE_WEBRTC_PUBLIC_IP")]
    pub webrtc_public_ip: Option<String>,

    /// STUN server URL used when 1:1 NAT public IP is unset (empty disables STUN).
    #[arg(long, env = "MOLCAJETE_SUNSHINE_STUN_SERVER")]
    pub stun_server: Option<String>,

    /// Optional TURN server URL (e.g. turn:turn.example.com:3478?transport=udp).
    #[arg(long, env = "MOLCAJETE_SUNSHINE_TURN_SERVER")]
    pub turn_server: Option<String>,

    /// Optional TURN username.
    #[arg(long, env = "MOLCAJETE_SUNSHINE_TURN_USERNAME")]
    pub turn_username: Option<String>,

    /// Optional TURN password.
    #[arg(long, env = "MOLCAJETE_SUNSHINE_TURN_PASSWORD")]
    pub turn_password: Option<String>,

    /// Tracing filter level (overridden by RUST_LOG when present).
    #[arg(long, env = "MOLCAJETE_SUNSHINE_LOG_LEVEL")]
    pub log_level: Option<String>,

    /// Log output format (text or json).
    #[arg(long, env = "MOLCAJETE_SUNSHINE_LOG_FORMAT", value_enum)]
    pub log_format: Option<LogFormat>,

    /// Address of the telemetry HTTP listener (/metrics, /healthz, /debug/pprof/*).
    #[arg(long, env = "MOLCAJETE_SUNSHINE_TELEMETRY_LISTEN")]
    pub telemetry_listen: Option<SocketAddr>,

    /// Serve CPU profiles on the telemetry listener (default: false).
    #[arg(
        long,
        env = "MOLCAJETE_SUNSHINE_PROFILING",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true"
    )]
    pub profiling: Option<bool>,
}

/// Settings loaded from `sunshine.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
    #[serde(default)]
    pub listen: Option<SocketAddr>,
    #[serde(default)]
    pub shared_secret: Option<String>,
    #[serde(default)]
    pub shared_secret_file: Option<PathBuf>,
    #[serde(default)]
    pub webrtc_udp_port: Option<u16>,
    #[serde(default)]
    pub webrtc_public_ip: Option<String>,
    #[serde(default)]
    pub stun_server: Option<String>,
    #[serde(default)]
    pub turn_server: Option<String>,
    #[serde(default)]
    pub turn_username: Option<String>,
    #[serde(default)]
    pub turn_password: Option<String>,
    #[serde(default)]
    pub log_level: Option<String>,
    #[serde(default)]
    pub log_format: Option<LogFormat>,
    #[serde(default)]
    pub telemetry_listen: Option<SocketAddr>,
    #[serde(default)]
    pub profiling: Option<bool>,
}

impl FileConfig {
    /// Reads and validates a `sunshine.toml` file.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// Loads `explicit` if given (failing if missing), otherwise loads
    /// `default_path` if it exists.
    pub fn load_optional(
        explicit: Option<&Path>,
        default_path: &Path,
    ) -> anyhow::Result<(Self, Option<PathBuf>)> {
        if let Some(path) = explicit {
            return Ok((Self::load(path)?, Some(path.to_path_buf())));
        }
        if default_path.exists() {
            return Ok((Self::load(default_path)?, Some(default_path.to_path_buf())));
        }
        Ok((Self::default(), None))
    }
}

/// Validated runtime configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub listen: SocketAddr,
    pub shared_secret: Option<String>,
    pub webrtc_udp_port: Option<u16>,
    pub webrtc_public_ip: Option<String>,
    pub stun_server: Option<String>,
    pub turn_server: Option<String>,
    pub turn_username: Option<String>,
    pub turn_password: Option<String>,
    pub log_level: String,
    pub log_format: LogFormat,
    pub telemetry_listen: Option<SocketAddr>,
    pub profiling: bool,
}

impl Config {
    /// Resolves CLI/env arguments without loading a configuration file.
    #[cfg(test)]
    pub fn from_args(args: CliArgs) -> anyhow::Result<Self> {
        Self::resolve(&args, &FileConfig::default())
    }

    /// Loads optional `sunshine.toml` and resolves settings (`flag > env > file > default`).
    pub fn load(args: &CliArgs) -> anyhow::Result<(Self, Option<PathBuf>)> {
        let (file, loaded_from) =
            FileConfig::load_optional(args.config.as_deref(), Path::new(DEFAULT_CONFIG_FILE))?;
        let config = Self::resolve(args, &file)?;
        config.require_shared_secret()?;
        Ok((config, loaded_from))
    }

    /// The shared secret, which the server does not run without: anyone
    /// who reached it could otherwise start sessions and read the
    /// decrypted connection parameters that molcajete-gateway sends to
    /// `/internal/*`. The gateway requires the secret on its side too.
    pub fn require_shared_secret(&self) -> anyhow::Result<&str> {
        match self.shared_secret.as_deref() {
            Some(secret) => Ok(secret),
            None => bail!(
                "a shared secret is required: set shared_secret_file or shared_secret in \
                 sunshine.toml, or --shared-secret-file / --shared-secret \
                 (MOLCAJETE_SUNSHINE_SHARED_SECRET_FILE, MOLCAJETE_SUNSHINE_SHARED_SECRET), to the \
                 secret that molcajete-gateway has for this plugin"
            ),
        }
    }

    /// Resolves effective settings from parsed CLI/env options and a config file.
    pub fn resolve(args: &CliArgs, file: &FileConfig) -> anyhow::Result<Self> {
        if args.shared_secret.is_some() && args.shared_secret_file.is_some() {
            bail!("--shared-secret and --shared-secret-file are mutually exclusive");
        }
        if args.shared_secret.is_none()
            && args.shared_secret_file.is_none()
            && file.shared_secret.is_some()
            && file.shared_secret_file.is_some()
        {
            bail!("shared_secret and shared_secret_file are mutually exclusive");
        }

        let shared_secret = if let Some(s) = &args.shared_secret {
            Some(parse_inline_secret(s, "--shared-secret")?)
        } else if let Some(path) = &args.shared_secret_file {
            Some(read_secret_file(path)?)
        } else if let Some(s) = &file.shared_secret {
            Some(parse_inline_secret(s, "shared_secret")?)
        } else if let Some(path) = &file.shared_secret_file {
            Some(read_secret_file(path)?)
        } else {
            None
        };

        let listen = match args.listen.or(file.listen) {
            Some(addr) => addr,
            None => DEFAULT_LISTEN
                .parse()
                .context("parsing default listen address")?,
        };

        let stun_raw = args
            .stun_server
            .as_deref()
            .or(file.stun_server.as_deref())
            .unwrap_or(DEFAULT_STUN_SERVER);
        let stun_server = Some(stun_raw.trim().to_string()).filter(|s| !s.is_empty());

        let webrtc_public_ip = args
            .webrtc_public_ip
            .as_deref()
            .or(file.webrtc_public_ip.as_deref())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let turn_server = args
            .turn_server
            .as_deref()
            .or(file.turn_server.as_deref())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let turn_username = args
            .turn_username
            .as_deref()
            .or(file.turn_username.as_deref())
            .map(ToOwned::to_owned)
            .filter(|s| !s.is_empty());

        let turn_password = args
            .turn_password
            .as_deref()
            .or(file.turn_password.as_deref())
            .map(ToOwned::to_owned)
            .filter(|s| !s.is_empty());

        let log_level = args
            .log_level
            .as_deref()
            .or(file.log_level.as_deref())
            .unwrap_or(DEFAULT_LOG_LEVEL)
            .to_string();

        Ok(Self {
            listen,
            shared_secret,
            webrtc_udp_port: args.webrtc_udp_port.or(file.webrtc_udp_port),
            webrtc_public_ip,
            stun_server,
            turn_server,
            turn_username,
            turn_password,
            log_level,
            log_format: args.log_format.or(file.log_format).unwrap_or_default(),
            telemetry_listen: args.telemetry_listen.or(file.telemetry_listen),
            profiling: args.profiling.or(file.profiling).unwrap_or(false),
        })
    }

    /// Returns resolved telemetry listener and logging settings.
    pub fn telemetry(&self) -> TelemetryConfig {
        TelemetryConfig {
            log_format: self.log_format,
            telemetry_listen: self.telemetry_listen,
            profiling: self.profiling,
        }
    }

    /// Names the settings that changed compared to `next` and require a full
    /// process restart to take effect.
    pub fn restart_required_changes(&self, next: &Self) -> Vec<&'static str> {
        let mut changed = Vec::new();
        if self.listen != next.listen {
            changed.push("listen");
        }
        if self.shared_secret != next.shared_secret {
            changed.push("shared_secret");
        }
        if self.webrtc_udp_port != next.webrtc_udp_port {
            changed.push("webrtc_udp_port");
        }
        if self.webrtc_public_ip != next.webrtc_public_ip {
            changed.push("webrtc_public_ip");
        }
        if self.stun_server != next.stun_server {
            changed.push("stun_server");
        }
        if self.turn_server != next.turn_server {
            changed.push("turn_server");
        }
        if self.turn_username != next.turn_username {
            changed.push("turn_username");
        }
        if self.turn_password != next.turn_password {
            changed.push("turn_password");
        }
        if self.log_level != next.log_level {
            changed.push("log_level");
        }
        if self.log_format != next.log_format {
            changed.push("log_format");
        }
        if self.telemetry_listen != next.telemetry_listen {
            changed.push("telemetry_listen");
        }
        if self.telemetry_listen.is_none() && self.profiling != next.profiling {
            changed.push("profiling");
        }
        changed
    }
}

fn parse_inline_secret(raw: &str, label: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        bail!("{label} must not be empty");
    }
    Ok(trimmed)
}

fn read_secret_file(path: &Path) -> anyhow::Result<String> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let trimmed = content.trim().to_string();
    if trimmed.is_empty() {
        bail!("shared secret file {} is empty", path.display());
    }
    Ok(trimmed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn webrtc_udp_port_defaults_to_ephemeral_mode() -> anyhow::Result<()> {
        let args = CliArgs::try_parse_from(["molcajete-sunshine"])?;
        let cfg = Config::resolve(&args, &FileConfig::default())?;
        assert_eq!(cfg.webrtc_udp_port, None);
        assert_eq!(cfg.listen, "0.0.0.0:4830".parse::<SocketAddr>()?);
        assert_eq!(
            cfg.stun_server.as_deref(),
            Some("stun:stun.l.google.com:19302")
        );
        assert_eq!(cfg.log_level, "info");
        assert_eq!(cfg.log_format, LogFormat::Text);
        assert_eq!(cfg.telemetry_listen, None);
        assert!(!cfg.profiling);
        Ok(())
    }

    #[test]
    fn a_shared_secret_is_required_to_run() -> anyhow::Result<()> {
        let bare = Config::from_args(CliArgs::try_parse_from(["molcajete-sunshine"])?)?;
        let error = bare.require_shared_secret().unwrap_err().to_string();
        assert!(
            error.contains("MOLCAJETE_SUNSHINE_SHARED_SECRET_FILE"),
            "{error}"
        );

        let args = CliArgs::try_parse_from(["molcajete-sunshine", "--shared-secret", " abc "])?;
        assert_eq!(Config::from_args(args)?.require_shared_secret()?, "abc");
        Ok(())
    }

    #[test]
    fn webrtc_udp_port_accepts_disable_and_explicit_port() -> anyhow::Result<()> {
        let disabled = CliArgs::try_parse_from(["molcajete-sunshine", "--webrtc-udp-port", "0"])?;
        assert_eq!(
            Config::resolve(&disabled, &FileConfig::default())?.webrtc_udp_port,
            Some(0)
        );

        let muxed = CliArgs::try_parse_from(["molcajete-sunshine", "--webrtc-udp-port", "4831"])?;
        assert_eq!(
            Config::resolve(&muxed, &FileConfig::default())?.webrtc_udp_port,
            Some(4831)
        );
        Ok(())
    }

    #[test]
    fn resolves_flag_over_file_over_default() -> anyhow::Result<()> {
        let file: FileConfig = toml::from_str(
            r#"
            listen = "127.0.0.1:4830"
            webrtc_udp_port = 4831
            stun_server = ""
            log_level = "debug"
            log_format = "json"
            telemetry_listen = "127.0.0.1:9102"
            profiling = true
            "#,
        )?;

        let empty = CliArgs::try_parse_from(["molcajete-sunshine"])?;
        let from_file = Config::resolve(&empty, &file)?;
        assert_eq!(from_file.listen, "127.0.0.1:4830".parse::<SocketAddr>()?);
        assert_eq!(from_file.webrtc_udp_port, Some(4831));
        assert_eq!(from_file.stun_server, None);
        assert_eq!(from_file.log_level, "debug");
        assert_eq!(from_file.log_format, LogFormat::Json);
        assert_eq!(from_file.telemetry_listen, Some("127.0.0.1:9102".parse()?));
        assert!(from_file.profiling);

        let overridden = CliArgs::try_parse_from([
            "molcajete-sunshine",
            "--listen",
            "0.0.0.0:4900",
            "--log-format",
            "text",
            "--profiling=false",
        ])?;
        let resolved = Config::resolve(&overridden, &file)?;
        assert_eq!(resolved.listen, "0.0.0.0:4900".parse::<SocketAddr>()?);
        assert_eq!(resolved.log_format, LogFormat::Text);
        assert!(!resolved.profiling);
        assert_eq!(resolved.telemetry_listen, Some("127.0.0.1:9102".parse()?));
        Ok(())
    }

    #[test]
    fn rejects_unknown_keys_and_parses_example_config() -> anyhow::Result<()> {
        assert!(toml::from_str::<FileConfig>("unknown_setting = true\n").is_err());

        let file: FileConfig = toml::from_str(include_str!("../sunshine.example.toml"))?;
        let empty = CliArgs::try_parse_from(["molcajete-sunshine"])?;
        let cfg = Config::resolve(&empty, &file)?;
        assert_eq!(cfg.listen, "127.0.0.1:4830".parse::<SocketAddr>()?);
        assert!(!cfg.profiling);
        Ok(())
    }

    #[test]
    fn profiling_is_hot_reloadable_when_telemetry_listen_is_set() -> anyhow::Result<()> {
        let args = CliArgs::try_parse_from(["molcajete-sunshine"])?;
        let mut base = Config::resolve(&args, &FileConfig::default())?;
        base.telemetry_listen = Some("127.0.0.1:9102".parse()?);

        let mut next = base.clone();
        next.profiling = true;
        assert!(base.restart_required_changes(&next).is_empty());

        next.listen = "0.0.0.0:4900".parse()?;
        next.telemetry_listen = None;
        assert_eq!(
            base.restart_required_changes(&next),
            vec!["listen", "telemetry_listen"]
        );
        Ok(())
    }
}
