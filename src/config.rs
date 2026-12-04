use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, bail};
use clap::Parser;

/// Command-line and environment configuration for `molcajete-sunshine`.
#[derive(Debug, Clone, Parser)]
#[command(name = "molcajete-sunshine", version, about)]
pub struct CliArgs {
    /// TCP bind address for HTTP, manifest, internal gateway API, WS, and client assets.
    #[arg(
        long,
        env = "MOLCAJETE_SUNSHINE_LISTEN",
        default_value = "0.0.0.0:4830"
    )]
    pub listen: SocketAddr,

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
    #[arg(
        long,
        env = "MOLCAJETE_SUNSHINE_STUN_SERVER",
        default_value = "stun:stun.l.google.com:19302"
    )]
    pub stun_server: String,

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
    #[arg(long, env = "MOLCAJETE_SUNSHINE_LOG_LEVEL", default_value = "info")]
    pub log_level: String,
}

/// Validated runtime configuration.
#[derive(Debug, Clone)]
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
}

impl Config {
    /// Resolve runtime config from parsed CLI/env options.
    pub fn from_args(args: CliArgs) -> anyhow::Result<Self> {
        if args.shared_secret.is_some() && args.shared_secret_file.is_some() {
            bail!("--shared-secret and --shared-secret-file are mutually exclusive");
        }

        let shared_secret = match (args.shared_secret, args.shared_secret_file) {
            (Some(s), None) => {
                let trimmed = s.trim().to_string();
                if trimmed.is_empty() {
                    bail!("--shared-secret must not be empty");
                }
                Some(trimmed)
            }
            (None, Some(path)) => {
                let content = std::fs::read_to_string(&path)
                    .with_context(|| format!("failed to read {}", path.display()))?;
                let trimmed = content.trim().to_string();
                if trimmed.is_empty() {
                    bail!("shared secret file {} is empty", path.display());
                }
                Some(trimmed)
            }
            (None, None) => None,
            (Some(_), Some(_)) => unreachable!(),
        };

        let stun_server = args
            .stun_server
            .trim()
            .is_empty()
            .not_then(|| args.stun_server.trim().to_string());

        let webrtc_public_ip = args
            .webrtc_public_ip
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let turn_server = args
            .turn_server
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Ok(Self {
            listen: args.listen,
            shared_secret,
            webrtc_udp_port: args.webrtc_udp_port,
            webrtc_public_ip,
            stun_server,
            turn_server,
            turn_username: args.turn_username.filter(|s| !s.is_empty()),
            turn_password: args.turn_password.filter(|s| !s.is_empty()),
            log_level: args.log_level,
        })
    }
}

trait BoolExt {
    fn not_then<T>(self, f: impl FnOnce() -> T) -> Option<T>;
}

impl BoolExt for bool {
    fn not_then<T>(self, f: impl FnOnce() -> T) -> Option<T> {
        if self { None } else { Some(f()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webrtc_udp_port_defaults_to_ephemeral_mode() -> anyhow::Result<()> {
        let args = CliArgs::try_parse_from(["molcajete-sunshine"])?;
        let cfg = Config::from_args(args)?;
        assert_eq!(cfg.webrtc_udp_port, None);
        Ok(())
    }

    #[test]
    fn webrtc_udp_port_accepts_disable_and_explicit_port() -> anyhow::Result<()> {
        let disabled = CliArgs::try_parse_from(["molcajete-sunshine", "--webrtc-udp-port", "0"])?;
        assert_eq!(Config::from_args(disabled)?.webrtc_udp_port, Some(0));

        let muxed = CliArgs::try_parse_from(["molcajete-sunshine", "--webrtc-udp-port", "4831"])?;
        assert_eq!(Config::from_args(muxed)?.webrtc_udp_port, Some(4831));
        Ok(())
    }
}
