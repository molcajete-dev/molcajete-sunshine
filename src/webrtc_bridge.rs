use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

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
use webrtc::ice::udp_mux::{UDPMuxDefault, UDPMuxParams};
use webrtc::ice::udp_network::UDPNetwork;
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::ice_transport::ice_candidate_type::RTCIceCandidateType;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::interceptor::registry::Registry;
use webrtc::media::Sample;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::rtp_transceiver::rtp_codec::RTCRtpCodecCapability;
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

/// Shared WebRTC configuration and single-port UDP mux across all active sessions.
#[derive(Clone)]
pub struct WebRtcContext {
    udp_network: UDPNetwork,
    public_ip: Option<String>,
    ice_servers: Vec<RTCIceServer>,
    client_ice_servers: Vec<IceServerConfig>,
}

impl WebRtcContext {
    pub async fn init(cfg: &Config) -> anyhow::Result<Option<Self>> {
        if cfg.webrtc_udp_port == 0 {
            info!("WebRTC disabled (--webrtc-udp-port=0); sessions will use WebSocket fallback");
            return Ok(None);
        }

        let bind_addr: SocketAddr = ([0, 0, 0, 0], cfg.webrtc_udp_port).into();
        let udp_socket = UdpSocket::bind(bind_addr)
            .await
            .with_context(|| format!("failed to bind WebRTC UDP mux on {bind_addr}"))?;
        let udp_mux = UDPMuxDefault::new(UDPMuxParams::new(udp_socket));
        info!(
            port = cfg.webrtc_udp_port,
            "WebRTC single-port UDP mux ready"
        );

        let mut ice_servers = Vec::new();
        let mut client_ice_servers = Vec::new();

        // Only attach STUN when 1:1 NAT public IP is not forcing Srflx/Host override,
        // because webrtc-ice disallows STUN + ICECandidateTypeSrflx together.
        if let Some(stun) = &cfg.stun_server {
            ice_servers.push(RTCIceServer {
                urls: vec![stun.clone()],
                ..Default::default()
            });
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
            udp_network: UDPNetwork::Muxed(udp_mux),
            public_ip: cfg.webrtc_public_ip.clone(),
            ice_servers,
            client_ice_servers,
        }))
    }

    pub fn client_ice_servers(&self) -> &[IceServerConfig] {
        &self.client_ice_servers
    }
}

/// Active WebRTC peer connection and RTP tracks for one streaming session.
pub struct WebRtcSession {
    pc: Arc<RTCPeerConnection>,
    video_track: Arc<TrackLocalStaticSample>,
    audio_track: Option<Arc<TrackLocalStaticSample>>,
    frame_duration: Duration,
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

        let mut registry = Registry::new();
        registry = register_default_interceptors(registry, &mut media_engine)
            .map_err(|e| anyhow!("{e}"))?;

        let mut setting_engine = SettingEngine::default();
        setting_engine.set_udp_network(ctx.udp_network.clone());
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
            "sunshine".to_owned(),
        ));
        pc.add_track(Arc::clone(&video_track) as Arc<dyn TrackLocal + Send + Sync>)
            .await
            .map_err(|e| anyhow!("{e}"))?;

        let audio_track = if audio_enabled {
            let track = Arc::new(TrackLocalStaticSample::new(
                RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_OPUS.to_owned(),
                    clock_rate: 48000,
                    channels: 2,
                    ..Default::default()
                },
                "audio".to_owned(),
                "sunshine".to_owned(),
            ));
            pc.add_track(Arc::clone(&track) as Arc<dyn TrackLocal + Send + Sync>)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            Some(track)
        } else {
            None
        };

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
            Box::pin(async move {
                debug!(channel = %label, "WebRTC data channel opened");
                dc.on_message(Box::new(move |msg: DataChannelMessage| {
                    if read_only {
                        return Box::pin(async {});
                    }
                    if let Ok(parsed) = serde_json::from_slice::<InputMessage>(&msg.data) {
                        let _ = input_tx.send(parsed);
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

        let frame_duration = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
        Ok((
            Self {
                pc,
                video_track,
                audio_track,
                frame_duration,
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
        let sample = Sample {
            data: bytes::Bytes::copy_from_slice(frame.raw()),
            timestamp: SystemTime::now(),
            duration: self.frame_duration,
            ..Default::default()
        };
        self.video_track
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
