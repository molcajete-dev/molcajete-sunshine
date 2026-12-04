use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, anyhow};
use moonlight_common::stream::audio::AudioFrame;
use moonlight_common::stream::proto::video::frame::OwnedVideoFrame;
use serde::Serialize;
use tokio::net::UdpSocket;
use tokio::sync::{Mutex, mpsc};
use tracing::{debug, info, warn};
use webrtc::api::APIBuilder;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MIME_TYPE_H264, MIME_TYPE_HEVC, MIME_TYPE_OPUS, MediaEngine};
use webrtc::api::setting_engine::SettingEngine;
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::ice::network_type::NetworkType;
use webrtc::ice::udp_mux::{UDPMuxDefault, UDPMuxParams};
use webrtc::ice::udp_network::{EphemeralUDP, UDPNetwork};
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::ice_transport::ice_candidate_type::RTCIceCandidateType;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::interceptor::registry::Registry;
use webrtc::media::Sample;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtp::extension::HeaderExtension;
use webrtc::rtp::extension::playout_delay_extension::PlayoutDelayExtension;
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpHeaderExtensionCapability, RTPCodecType,
};
use webrtc::rtp_transceiver::rtp_sender::RTCRtpSender;
use webrtc::track::track_local::TrackLocal;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;

use crate::config::Config;
use crate::sunshine::{CodecPreference, InputMessage};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IceServerConfig {
    pub urls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// Shared WebRTC configuration and UDP transport across all active sessions.
#[derive(Clone)]
pub struct WebRtcContext {
    udp_network: UDPNetwork,
    mux_single_ip: bool,
    public_ip: Option<String>,
    ice_servers: Vec<RTCIceServer>,
    client_ice_servers: Vec<IceServerConfig>,
}

impl WebRtcContext {
    pub async fn init(cfg: &Config) -> anyhow::Result<Option<Self>> {
        let (udp_network, mux_single_ip) = match cfg.webrtc_udp_port {
            Some(0) => {
                info!(
                    "WebRTC disabled (--webrtc-udp-port=0); sessions will use WebSocket fallback"
                );
                return Ok(None);
            }
            None => {
                info!("WebRTC ephemeral per-interface UDP ready");
                (UDPNetwork::Ephemeral(EphemeralUDP::default()), false)
            }
            Some(port) => {
                let bind_addr: SocketAddr = ([0, 0, 0, 0], port).into();
                let udp_socket = UdpSocket::bind(bind_addr)
                    .await
                    .with_context(|| format!("failed to bind WebRTC UDP mux on {bind_addr}"))?;
                let udp_mux = UDPMuxDefault::new(UDPMuxParams::new(udp_socket));
                info!(port, "WebRTC single-port UDP mux ready");
                (UDPNetwork::Muxed(udp_mux), true)
            }
        };

        let mut ice_servers = Vec::new();
        let mut client_ice_servers = Vec::new();

        // Always expose STUN to the browser client; only attach STUN on the server when
        // 1:1 NAT public IP is unset so we do not issue redundant STUN queries.
        if let Some(stun) = &cfg.stun_server {
            if cfg.webrtc_public_ip.is_none() {
                ice_servers.push(RTCIceServer {
                    urls: vec![stun.clone()],
                    ..Default::default()
                });
            }
            client_ice_servers.push(IceServerConfig {
                urls: vec![stun.clone()],
                username: None,
                credential: None,
            });
        }

        if let Some(turn) = &cfg.turn_server {
            ice_servers.push(RTCIceServer {
                urls: vec![turn.clone()],
                username: cfg.turn_username.clone().unwrap_or_default(),
                credential: cfg.turn_password.clone().unwrap_or_default(),
            });
            client_ice_servers.push(IceServerConfig {
                urls: vec![turn.clone()],
                username: cfg.turn_username.clone(),
                credential: cfg.turn_password.clone(),
            });
        }

        Ok(Some(Self {
            udp_network,
            mux_single_ip,
            public_ip: cfg.webrtc_public_ip.clone(),
            ice_servers,
            client_ice_servers,
        }))
    }

    pub fn client_ice_servers(&self) -> &[IceServerConfig] {
        &self.client_ice_servers
    }
}

/// Returns the primary outbound IPv4 address via OS routing table lookup without sending traffic.
fn primary_local_ipv4() -> Option<IpAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    let ip = sock.local_addr().ok()?.ip();
    (ip.is_ipv4() && !ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

const PLAYOUT_DELAY_EXTENSION_URI: &str =
    "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay";
const VIDEO_CLOCK_RATE_HZ: f64 = 90_000.0;
const MIN_VIDEO_STEP_TICKS: u64 = 90; // 1 ms at 90 kHz
const MAX_VIDEO_STEP_TICKS: u64 = 90_000; // 1000 ms at 90 kHz

/// Tracks wall-clock elapsed time in 90 kHz RTP ticks so `TrackLocalStaticSample`
/// advances video RTP timestamps accurately when capture fps varies or drops below nominal fps.
#[derive(Debug)]
struct VideoFrameClock {
    default_ticks: u64,
    origin: Option<Instant>,
    emitted_ticks: u64,
}

impl VideoFrameClock {
    fn new(fps: u32) -> Self {
        let default_ticks = (VIDEO_CLOCK_RATE_HZ / f64::from(fps.max(1)))
            .round()
            .clamp(MIN_VIDEO_STEP_TICKS as f64, MAX_VIDEO_STEP_TICKS as f64)
            as u64;
        Self {
            default_ticks,
            origin: None,
            emitted_ticks: 0,
        }
    }

    fn next_duration(&mut self, now: Instant) -> Duration {
        let ticks = match self.origin {
            None => {
                self.origin = Some(now);
                self.emitted_ticks = self.default_ticks;
                self.default_ticks
            }
            Some(origin) => {
                let elapsed_ticks = (now.saturating_duration_since(origin).as_secs_f64()
                    * VIDEO_CLOCK_RATE_HZ)
                    .round() as u64;
                let target_ticks = elapsed_ticks.saturating_add(self.default_ticks);
                let raw_delta = target_ticks.saturating_sub(self.emitted_ticks);
                if raw_delta > MAX_VIDEO_STEP_TICKS {
                    // Rebase after long idle gaps so the RTP clock stays aligned without jumping
                    // multiple seconds in a single frame.
                    self.origin = Some(now);
                    self.emitted_ticks = self.default_ticks;
                    MAX_VIDEO_STEP_TICKS
                } else {
                    let clamped = raw_delta.max(MIN_VIDEO_STEP_TICKS);
                    self.emitted_ticks = self.emitted_ticks.saturating_add(clamped);
                    clamped
                }
            }
        };
        // Add half a tick so `TrackLocalStaticSample`'s `(secs * 90_000.0) as u32` truncation
        // recovers the exact integer tick count without cumulative rounding drift.
        Duration::from_secs_f64((ticks as f64 + 0.5) / VIDEO_CLOCK_RATE_HZ)
    }
}

/// Active WebRTC peer connection and RTP tracks for one streaming session.
pub struct WebRtcSession {
    pc: Arc<RTCPeerConnection>,
    video_track: Arc<TrackLocalStaticSample>,
    audio_track: Option<Arc<TrackLocalStaticSample>>,
    video_clock: Mutex<VideoFrameClock>,
    pending_remote_ice: Mutex<Vec<RTCIceCandidateInit>>,
    has_remote_desc: Mutex<bool>,
}

/// Parameters used to initialize a WebRTC peer connection from a browser SDP offer.
pub struct WebRtcOfferParams {
    pub offer_sdp: String,
    pub codec: CodecPreference,
    pub fps: u32,
    pub audio_enabled: bool,
    pub read_only: bool,
}

impl WebRtcSession {
    pub async fn create_from_offer(
        ctx: &WebRtcContext,
        params: WebRtcOfferParams,
        ice_tx: mpsc::UnboundedSender<RTCIceCandidateInit>,
        input_tx: mpsc::UnboundedSender<InputMessage>,
        idr_tx: mpsc::UnboundedSender<()>,
    ) -> anyhow::Result<(Self, String)> {
        let WebRtcOfferParams {
            offer_sdp,
            codec,
            fps,
            audio_enabled,
            read_only,
        } = params;
        let mut media_engine = MediaEngine::default();
        media_engine
            .register_default_codecs()
            .map_err(|e| anyhow!("{e}"))?;
        // Ask supporting browsers to render video frames immediately without the default
        // 10 ms VCMTiming render buffer; peers without the extension simply ignore it.
        media_engine
            .register_header_extension(
                RTCRtpHeaderExtensionCapability {
                    uri: PLAYOUT_DELAY_EXTENSION_URI.to_owned(),
                },
                RTPCodecType::Video,
                None,
            )
            .map_err(|e| anyhow!("{e}"))?;

        let mut registry = Registry::new();
        registry = register_default_interceptors(registry, &mut media_engine)
            .map_err(|e| anyhow!("{e}"))?;

        let mut setting_engine = SettingEngine::default();
        setting_engine.set_udp_network(ctx.udp_network.clone());
        if ctx.mux_single_ip {
            // Single-port UDPMuxDefault binds 0.0.0.0:<port>; webrtc-ice clones the same
            // UDPMuxConn for every gathered local IP, so restrict mux gathering to one IPv4
            // address to avoid competing recv_loop tasks stealing STUN/DTLS packets.
            setting_engine.set_network_types(vec![NetworkType::Udp4]);
            let selected_ip: Arc<OnceLock<IpAddr>> = Arc::new(OnceLock::new());
            if let Some(primary) = primary_local_ipv4() {
                let _ = selected_ip.set(primary);
            }
            setting_engine.set_ip_filter(Box::new(move |ip| {
                ip.is_ipv4()
                    && !ip.is_loopback()
                    && !ip.is_unspecified()
                    && *selected_ip.get_or_init(|| ip) == ip
            }));
        }
        if let Some(public_ip) = &ctx.public_ip {
            setting_engine.set_nat_1to1_ips(vec![public_ip.clone()], RTCIceCandidateType::Host);
        }

        let api = APIBuilder::new()
            .with_media_engine(media_engine)
            .with_interceptor_registry(registry)
            .with_setting_engine(setting_engine)
            .build();

        let pc = Arc::new(
            api.new_peer_connection(RTCConfiguration {
                ice_servers: ctx.ice_servers.clone(),
                ..Default::default()
            })
            .await
            .map_err(|e| anyhow!("{e}"))?,
        );

        let video_mime = match codec {
            CodecPreference::Hevc => MIME_TYPE_HEVC,
            CodecPreference::H264 => MIME_TYPE_H264,
        };
        let video_track = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: video_mime.to_owned(),
                ..Default::default()
            },
            "video".to_owned(),
            // Separate stream ids keep the browser from lip-syncing video to the audio jitter
            // buffer, which otherwise holds every frame back by the audio playout delay.
            "sunshine-video".to_owned(),
        ));
        let video_sender = pc
            .add_track(Arc::clone(&video_track) as Arc<dyn TrackLocal + Send + Sync>)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        spawn_video_rtcp_reader(video_sender, idr_tx.clone());

        let audio_track = if audio_enabled {
            let track = Arc::new(TrackLocalStaticSample::new(
                RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_OPUS.to_owned(),
                    clock_rate: 48000,
                    channels: 2,
                    ..Default::default()
                },
                "audio".to_owned(),
                "sunshine-audio".to_owned(),
            ));
            let audio_sender = pc
                .add_track(Arc::clone(&track) as Arc<dyn TrackLocal + Send + Sync>)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            spawn_audio_rtcp_drain(audio_sender);
            Some(track)
        } else {
            None
        };

        pc.on_peer_connection_state_change(Box::new(move |state: RTCPeerConnectionState| {
            let idr_tx = idr_tx.clone();
            Box::pin(async move {
                if state == RTCPeerConnectionState::Connected {
                    let _ = idr_tx.send(());
                }
            })
        }));

        pc.on_ice_candidate(Box::new(move |candidate: Option<RTCIceCandidate>| {
            let ice_tx = ice_tx.clone();
            Box::pin(async move {
                if let Some(cand) = candidate
                    && let Ok(init) = cand.to_json()
                {
                    let _ = ice_tx.send(init);
                }
            })
        }));

        pc.on_data_channel(Box::new(move |dc| {
            let input_tx = input_tx.clone();
            let label = dc.label().to_owned();
            let label_close = label.clone();
            let label_err = label.clone();
            let label_msg = label.clone();
            Box::pin(async move {
                debug!(channel = %label, "WebRTC data channel opened");
                dc.on_close(Box::new(move || {
                    let label = label_close.clone();
                    Box::pin(async move {
                        debug!(channel = %label, "WebRTC data channel closed");
                    })
                }));
                dc.on_error(Box::new(move |err| {
                    let label = label_err.clone();
                    Box::pin(async move {
                        warn!(channel = %label, error = %err, "WebRTC data channel error");
                    })
                }));
                dc.on_message(Box::new(move |msg: DataChannelMessage| {
                    if read_only {
                        return Box::pin(async {});
                    }
                    match serde_json::from_slice::<InputMessage>(&msg.data) {
                        Ok(parsed) => {
                            let _ = input_tx.send(parsed);
                        }
                        Err(err) => {
                            warn!(channel = %label_msg, error = %err, "failed to parse DataChannel input message");
                        }
                    }
                    Box::pin(async {})
                }));
            })
        }));

        let offer = RTCSessionDescription::offer(offer_sdp).map_err(|e| anyhow!("{e}"))?;
        pc.set_remote_description(offer)
            .await
            .map_err(|e| anyhow!("{e}"))?;

        let answer = pc.create_answer(None).await.map_err(|e| anyhow!("{e}"))?;
        let answer_sdp = answer.sdp.clone();
        pc.set_local_description(answer)
            .await
            .map_err(|e| anyhow!("{e}"))?;

        Ok((
            Self {
                pc,
                video_track,
                audio_track,
                video_clock: Mutex::new(VideoFrameClock::new(fps)),
                pending_remote_ice: Mutex::new(Vec::new()),
                has_remote_desc: Mutex::new(true),
            },
            answer_sdp,
        ))
    }

    pub async fn add_ice_candidate(&self, candidate: RTCIceCandidateInit) {
        if *self.has_remote_desc.lock().await {
            if let Err(err) = self.pc.add_ice_candidate(candidate).await {
                warn!(error = %err, "failed to add remote ICE candidate");
            }
        } else {
            self.pending_remote_ice.lock().await.push(candidate);
        }
    }

    pub async fn write_video(&self, frame: &OwnedVideoFrame) -> anyhow::Result<()> {
        let duration = self.video_clock.lock().await.next_duration(Instant::now());
        let sample = Sample {
            data: bytes::Bytes::copy_from_slice(frame.raw()),
            timestamp: SystemTime::now(),
            duration,
            ..Default::default()
        };
        self.video_track
            .sample_writer()
            .with_extension(HeaderExtension::PlayoutDelay(PlayoutDelayExtension::new(
                0, 0,
            )))
            .write_sample(&sample)
            .await
            .map_err(|e| anyhow!("{e}"))
    }

    pub async fn write_audio(&self, frame: &AudioFrame<bytes::Bytes>) -> anyhow::Result<()> {
        let Some(track) = &self.audio_track else {
            return Ok(());
        };
        let sample = Sample {
            data: frame.buffer.clone(),
            timestamp: SystemTime::now(),
            // Moonlight Sunshine default Opus packet duration is 5ms (20ms/10ms/5ms).
            duration: Duration::from_millis(5),
            ..Default::default()
        };
        track
            .write_sample(&sample)
            .await
            .map_err(|e| anyhow!("{e}"))
    }

    pub async fn close(self) {
        if let Err(err) = self.pc.close().await {
            debug!(error = %err, "WebRTC peer connection close error");
        }
    }
}

fn spawn_video_rtcp_reader(sender: Arc<RTCRtpSender>, idr_tx: mpsc::UnboundedSender<()>) {
    tokio::spawn(async move {
        while let Ok((packets, _)) = sender.read_rtcp().await {
            if packets.iter().any(|pkt| {
                pkt.as_any().is::<PictureLossIndication>() || pkt.as_any().is::<FullIntraRequest>()
            }) {
                let _ = idr_tx.send(());
            }
        }
    });
}

fn spawn_audio_rtcp_drain(sender: Arc<RTCRtpSender>) {
    tokio::spawn(async move { while sender.read_rtcp().await.is_ok() {} });
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::config::CliArgs;

    fn test_config(webrtc_udp_port: Option<u16>, webrtc_public_ip: Option<&str>) -> Config {
        let mut args = vec!["molcajete-sunshine"];
        let port_str = webrtc_udp_port.map(|p| p.to_string());
        if let Some(p) = &port_str {
            args.push("--webrtc-udp-port");
            args.push(p);
        }
        if let Some(ip) = webrtc_public_ip {
            args.push("--webrtc-public-ip");
            args.push(ip);
        }
        let parsed = CliArgs::parse_from(args);
        Config::from_args(parsed).unwrap_or_else(|err| panic!("valid test config: {err}"))
    }

    #[tokio::test]
    async fn init_returns_none_when_disabled() -> anyhow::Result<()> {
        let cfg = test_config(Some(0), None);
        assert!(WebRtcContext::init(&cfg).await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn init_uses_ephemeral_by_default_and_skips_server_stun_with_public_ip()
    -> anyhow::Result<()> {
        let cfg_default = test_config(None, None);
        let ctx = WebRtcContext::init(&cfg_default)
            .await?
            .ok_or_else(|| anyhow!("expected WebRtcContext"))?;
        assert!(!ctx.mux_single_ip);
        assert_eq!(ctx.ice_servers.len(), 1);
        assert_eq!(ctx.client_ice_servers.len(), 1);

        let cfg_nat = test_config(None, Some("203.0.113.10"));
        let ctx_nat = WebRtcContext::init(&cfg_nat)
            .await?
            .ok_or_else(|| anyhow!("expected WebRtcContext"))?;
        assert!(!ctx_nat.mux_single_ip);
        assert!(ctx_nat.ice_servers.is_empty());
        assert_eq!(ctx_nat.client_ice_servers.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn init_binds_single_ip_mux_when_explicit_port_given() -> anyhow::Result<()> {
        let probe = std::net::UdpSocket::bind("127.0.0.1:0")?;
        let port = probe.local_addr()?.port();
        drop(probe);

        let cfg = test_config(Some(port), None);
        let ctx = WebRtcContext::init(&cfg)
            .await?
            .ok_or_else(|| anyhow!("expected WebRtcContext"))?;
        assert!(ctx.mux_single_ip);
        Ok(())
    }

    #[test]
    fn video_frame_clock_tracks_actual_fps_without_cumulative_drift() {
        let mut clock = VideoFrameClock::new(120);
        let start = Instant::now();
        let mut total_ticks = 0u64;

        for i in 0..100 {
            let d = clock.next_duration(start + Duration::from_millis(i * 20));
            let truncated = (d.as_secs_f64() * VIDEO_CLOCK_RATE_HZ) as u32;
            total_ticks += u64::from(truncated);
        }

        // 99 intervals of 20 ms = 1980 ms = 178_200 ticks, plus one initial nominal frame (750 ticks).
        let expected = 99 * 1800 + clock.default_ticks;
        let diff = total_ticks.abs_diff(expected);
        assert!(
            diff <= clock.default_ticks,
            "total_ticks={total_ticks} expected={expected} diff={diff}"
        );
    }

    #[test]
    fn video_frame_clock_clamps_bursts_and_rebases_after_idle_gap() {
        let mut clock = VideoFrameClock::new(60);
        let t0 = Instant::now();

        let first = clock.next_duration(t0);
        assert_eq!(
            (first.as_secs_f64() * VIDEO_CLOCK_RATE_HZ) as u32,
            clock.default_ticks as u32
        );

        // Sub-millisecond burst must clamp to MIN_VIDEO_STEP_TICKS (90 ticks = 1 ms).
        let burst = clock.next_duration(t0 + Duration::from_micros(200));
        assert_eq!(
            (burst.as_secs_f64() * VIDEO_CLOCK_RATE_HZ) as u32,
            MIN_VIDEO_STEP_TICKS as u32
        );

        // Long idle gap must clamp to MAX_VIDEO_STEP_TICKS and rebase so subsequent frames stay normal.
        let t_after_idle = t0 + Duration::from_millis(2500);
        let after_idle = clock.next_duration(t_after_idle);
        assert_eq!(
            (after_idle.as_secs_f64() * VIDEO_CLOCK_RATE_HZ) as u32,
            MAX_VIDEO_STEP_TICKS as u32
        );

        let resumed = clock.next_duration(t_after_idle + Duration::from_millis(16));
        let resumed_ticks = (resumed.as_secs_f64() * VIDEO_CLOCK_RATE_HZ) as u32;
        assert!(
            (1400..=1500).contains(&resumed_ticks),
            "expected ~1440 ticks after rebase, got {resumed_ticks}"
        );
    }

    #[tokio::test]
    async fn create_from_offer_negotiates_split_streams_and_playout_delay() -> anyhow::Result<()> {
        let mut client_me = MediaEngine::default();
        client_me
            .register_default_codecs()
            .map_err(|e| anyhow!("{e}"))?;
        client_me
            .register_header_extension(
                RTCRtpHeaderExtensionCapability {
                    uri: PLAYOUT_DELAY_EXTENSION_URI.to_owned(),
                },
                RTPCodecType::Video,
                None,
            )
            .map_err(|e| anyhow!("{e}"))?;
        let client_api = APIBuilder::new().with_media_engine(client_me).build();
        let client_pc = client_api
            .new_peer_connection(RTCConfiguration::default())
            .await
            .map_err(|e| anyhow!("{e}"))?;
        let _ = client_pc
            .add_transceiver_from_kind(RTPCodecType::Video, None)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        let _ = client_pc
            .add_transceiver_from_kind(RTPCodecType::Audio, None)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        let offer = client_pc
            .create_offer(None)
            .await
            .map_err(|e| anyhow!("{e}"))?;

        let ctx = WebRtcContext::init(&test_config(None, None))
            .await?
            .ok_or_else(|| anyhow!("expected WebRtcContext"))?;
        let (ice_tx, _ice_rx) = mpsc::unbounded_channel();
        let (input_tx, _input_rx) = mpsc::unbounded_channel();
        let (idr_tx, _idr_rx) = mpsc::unbounded_channel();

        let (session, answer_sdp) = WebRtcSession::create_from_offer(
            &ctx,
            WebRtcOfferParams {
                offer_sdp: offer.sdp,
                codec: CodecPreference::H264,
                fps: 60,
                audio_enabled: true,
                read_only: false,
            },
            ice_tx,
            input_tx,
            idr_tx,
        )
        .await?;

        assert!(answer_sdp.contains("msid:sunshine-video video"));
        assert!(answer_sdp.contains("msid:sunshine-audio audio"));
        assert!(answer_sdp.contains(PLAYOUT_DELAY_EXTENSION_URI));

        session.close().await;
        let _ = client_pc.close().await;
        Ok(())
    }
}
