use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bytes::{BufMut, BytesMut};
use futures_util::{SinkExt, StreamExt};
use moonlight_common::stream::video::{FrameType, VideoFormat};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;

use crate::server::AppState;
use crate::session::SessionSpec;
use crate::sunshine::{
    CodecPreference, InputMessage, MoonlightRustEngine, MouseMode, StreamEvent, StreamOptions,
    TransportPreference,
};
use crate::webrtc_bridge::{IceServerConfig, WebRtcOfferParams, WebRtcSession};

const MEDIA_FRAME_VIDEO: u8 = 0x01;
const MEDIA_FRAME_AUDIO: u8 = 0x02;
const VIDEO_FLAG_KEYFRAME: u8 = 0x01;
const VIDEO_FLAG_HEVC: u8 = 0x02;

#[derive(Debug, Deserialize)]
pub struct WsQuery {
    pub session: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum ClientToServerMessage {
    Hello {
        width: u32,
        height: u32,
        #[serde(rename = "devicePixelRatio", default = "default_dpr")]
        #[allow(dead_code)]
        device_pixel_ratio: f32,
    },
    Offer {
        sdp: String,
    },
    Ice {
        candidate: Option<RTCIceCandidateInit>,
    },
    Fallback {
        reason: String,
    },
    Idr,
    Input {
        event: InputMessage,
    },
}

fn default_dpr() -> f32 {
    1.0
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionClientConfig {
    width: u32,
    height: u32,
    fps: u32,
    codec: CodecPreference,
    transport: TransportPreference,
    mouse_mode: MouseMode,
    gamepad: bool,
    audio: bool,
    read_only: bool,
    webrtc_enabled: bool,
    ice_servers: Vec<IceServerConfig>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum ServerToClientMessage {
    Ready {
        config: SessionClientConfig,
    },
    Status {
        kind: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Answer {
        sdp: String,
    },
    Ice {
        candidate: Option<RTCIceCandidateInit>,
    },
    Fallback {
        codec: CodecPreference,
        width: u32,
        height: u32,
        fps: u32,
        #[serde(rename = "hasAudio")]
        has_audio: bool,
    },
    Error {
        message: String,
    },
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    Query(query): Query<WsQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let Some(spec) = state.sessions.consume_token(&query.session).await else {
        return (StatusCode::UNAUTHORIZED, "Invalid or expired session token").into_response();
    };

    ws.on_upgrade(move |socket| run_ws_session(socket, spec, state))
}

async fn send_json(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    msg: &ServerToClientMessage,
) -> Result<(), axum::Error> {
    let text = serde_json::to_string(msg).unwrap_or_default();
    tx.send(Message::Text(text.into())).await
}

async fn run_ws_session(socket: WebSocket, spec: SessionSpec, state: Arc<AppState>) {
    let session_id = spec.session_id.clone();
    let cancel = spec.cancel.clone();
    let read_only = spec.restrictions.read_only;
    let mut session_metrics = SessionGuard::new();

    info!(
        session_id = %session_id,
        connection_id = %spec.connection_id,
        user = %spec.username,
        "WebSocket client connected"
    );

    let (mut ws_tx, mut ws_rx) = socket.split();

    // 1. Wait for client hello (viewport dimensions) or cancellation.
    let hello = tokio::select! {
        _ = cancel.cancelled() => {
            session_metrics.set_outcome("cancelled");
            state.sessions.finish(&session_id).await;
            return;
        }
        _ = tokio::time::sleep(Duration::from_secs(10)) => {
            session_metrics.set_outcome("handshake_timeout");
            let _ = send_json(&mut ws_tx, &ServerToClientMessage::Error {
                message: "Timed out waiting for client handshake".to_string(),
            }).await;
            state.sessions.finish(&session_id).await;
            return;
        }
        msg = wait_for_hello(&mut ws_rx) => match msg {
            Some(dims) => dims,
            None => {
                session_metrics.set_outcome("closed");
                state.sessions.finish(&session_id).await;
                return;
            }
        }
    };

    let opts = match StreamOptions::from_parameters(&spec.parameters, hello.0, hello.1) {
        Ok(opts) => opts,
        Err(err) => {
            session_metrics.set_outcome("invalid_params");
            let _ = send_json(
                &mut ws_tx,
                &ServerToClientMessage::Error {
                    message: err.to_string(),
                },
            )
            .await;
            state.sessions.finish(&session_id).await;
            return;
        }
    };

    // 2. Connect to the Sunshine host.
    let connect_started = Instant::now();
    let started = tokio::select! {
        _ = cancel.cancelled() => {
            session_metrics.set_outcome("cancelled");
            state.sessions.finish(&session_id).await;
            return;
        }
        res = MoonlightRustEngine::connect(&opts) => match res {
            Ok(s) => {
                metrics::histogram!("molcajete_sunshine_host_connect_seconds", "outcome" => "ok")
                    .record(connect_started.elapsed().as_secs_f64());
                s
            }
            Err(err) => {
                metrics::histogram!("molcajete_sunshine_host_connect_seconds", "outcome" => "error")
                    .record(connect_started.elapsed().as_secs_f64());
                session_metrics.set_outcome("connect_failed");
                let msg = format!("Failed to connect to Sunshine host: {err}");
                warn!(session_id = %session_id, error = %msg);
                let _ = send_json(&mut ws_tx, &ServerToClientMessage::Status {
                    kind: "failed",
                    title: Some("Sunshine connection failed".to_string()),
                    detail: Some(msg.clone()),
                }).await;
                let _ = send_json(&mut ws_tx, &ServerToClientMessage::Error { message: msg }).await;
                state.sessions.finish(&session_id).await;
                return;
            }
        }
    };

    let mut engine = started.engine;
    let webrtc_enabled = state.webrtc.is_some() && opts.transport != TransportPreference::Ws;
    let ice_servers = state
        .webrtc
        .as_ref()
        .map(|ctx| ctx.client_ice_servers().to_vec())
        .unwrap_or_default();

    let ready = ServerToClientMessage::Ready {
        config: SessionClientConfig {
            width: started.width,
            height: started.height,
            fps: started.fps,
            codec: started.negotiated_codec,
            transport: opts.transport,
            mouse_mode: opts.mouse_mode,
            gamepad: opts.gamepad,
            audio: opts.audio,
            read_only,
            webrtc_enabled,
            ice_servers,
        },
    };
    if send_json(&mut ws_tx, &ready).await.is_err() {
        engine.shutdown().await;
        state.sessions.finish(&session_id).await;
        return;
    }

    let (rtc_ice_tx, mut rtc_ice_rx) = mpsc::unbounded_channel::<RTCIceCandidateInit>();
    let (dc_input_tx, mut dc_input_rx) = mpsc::unbounded_channel::<InputMessage>();
    let (rtc_idr_tx, mut rtc_idr_rx) = mpsc::unbounded_channel::<()>();

    let mut rtc_session: Option<WebRtcSession> = None;
    let mut ws_fallback_active = !webrtc_enabled;
    let mut last_video_at: Option<Instant> = None;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                session_metrics.set_outcome("cancelled");
                debug!(session_id = %session_id, "session cancelled by gateway");
                break;
            }

            Some(()) = rtc_idr_rx.recv() => {
                metrics::counter!("molcajete_sunshine_idr_requests_total", "source" => "webrtc")
                    .increment(1);
                let _ = engine.request_idr();
            }

            Some(cand) = rtc_ice_rx.recv() => {
                if send_json(&mut ws_tx, &ServerToClientMessage::Ice { candidate: Some(cand) }).await.is_err() {
                    break;
                }
            }

            Some(input_msg) = dc_input_rx.recv() => {
                let mut batch = Vec::with_capacity(16);
                batch.push(input_msg);
                while batch.len() < 64 {
                    match dc_input_rx.try_recv() {
                        Ok(next) => batch.push(next),
                        Err(_) => break,
                    }
                }
                for coalesced in coalesce_input_batch(batch) {
                    forward_input(&mut engine, &session_id, "datachannel", read_only, coalesced);
                }
            }

            ws_item = ws_rx.next() => {
                match ws_item {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(client_msg) = serde_json::from_str::<ClientToServerMessage>(&text) else {
                            continue;
                        };
                        match client_msg {
                            ClientToServerMessage::Offer { sdp } => {
                                if !webrtc_enabled || opts.transport == TransportPreference::Ws {
                                    continue;
                                }
                                let Some(rtc_ctx) = state.webrtc.as_ref() else {
                                    continue;
                                };
                                if let Some(prev) = rtc_session.take() {
                                    prev.close().await;
                                }
                                match WebRtcSession::create_from_offer(
                                    rtc_ctx,
                                    WebRtcOfferParams {
                                        offer_sdp: sdp,
                                        codec: started.negotiated_codec,
                                        fps: started.fps,
                                        audio_enabled: opts.audio,
                                        read_only,
                                    },
                                    rtc_ice_tx.clone(),
                                    dc_input_tx.clone(),
                                    rtc_idr_tx.clone(),
                                ).await {
                                    Ok((sess, answer_sdp)) => {
                                        rtc_session = Some(sess);
                                        ws_fallback_active = false;
                                        if send_json(&mut ws_tx, &ServerToClientMessage::Answer { sdp: answer_sdp }).await.is_err() {
                                            break;
                                        }
                                        metrics::counter!("molcajete_sunshine_idr_requests_total", "source" => "webrtc")
                                            .increment(1);
                                        let _ = engine.request_idr();
                                    }
                                    Err(err) => {
                                        warn!(session_id = %session_id, error = %err, "WebRTC offer handling failed");
                                        metrics::counter!("molcajete_sunshine_webrtc_fallbacks_total", "reason" => "offer_failed")
                                            .increment(1);
                                        if opts.transport == TransportPreference::Auto {
                                            ws_fallback_active = true;
                                            let _ = send_json(&mut ws_tx, &ServerToClientMessage::Fallback {
                                                codec: started.negotiated_codec,
                                                width: started.width,
                                                height: started.height,
                                                fps: started.fps,
                                                has_audio: opts.audio,
                                            }).await;
                                            metrics::counter!("molcajete_sunshine_idr_requests_total", "source" => "fallback")
                                                .increment(1);
                                            let _ = engine.request_idr();
                                        } else {
                                            let _ = send_json(&mut ws_tx, &ServerToClientMessage::Error {
                                                message: format!("WebRTC failed: {err}"),
                                            }).await;
                                            break;
                                        }
                                    }
                                }
                            }
                            ClientToServerMessage::Ice { candidate: Some(cand) } => {
                                if let Some(sess) = &rtc_session {
                                    sess.add_ice_candidate(cand).await;
                                }
                            }
                            ClientToServerMessage::Ice { candidate: None } => {}
                            ClientToServerMessage::Fallback { reason } => {
                                info!(session_id = %session_id, reason = %reason, "switching session to WebSocket fallback");
                                metrics::counter!("molcajete_sunshine_webrtc_fallbacks_total", "reason" => "client_fallback")
                                    .increment(1);
                                if let Some(sess) = rtc_session.take() {
                                    sess.close().await;
                                }
                                ws_fallback_active = true;
                                metrics::counter!("molcajete_sunshine_idr_requests_total", "source" => "fallback")
                                    .increment(1);
                                let _ = engine.request_idr();
                            }
                            ClientToServerMessage::Idr => {
                                metrics::counter!("molcajete_sunshine_idr_requests_total", "source" => "client")
                                    .increment(1);
                                let _ = engine.request_idr();
                            }
                            ClientToServerMessage::Input { event } => {
                                forward_input(&mut engine, &session_id, "ws", read_only, event);
                            }
                            ClientToServerMessage::Hello { .. } => {}
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(err)) => {
                        debug!(session_id = %session_id, error = %err, "WebSocket read error");
                        break;
                    }
                    _ => {}
                }
            }

            stream_res = engine.next_event() => {
                match stream_res {
                    Ok(Some(StreamEvent::VideoFrame { frame, codec })) => {
                        let now = Instant::now();
                        if let Some(prev) = last_video_at.replace(now) {
                            let interval = now.duration_since(prev).as_secs_f64();
                            if interval < 1.0 {
                                metrics::histogram!("molcajete_sunshine_frame_interval_seconds", "kind" => "video")
                                    .record(interval);
                            }
                        }
                        let transport = if ws_fallback_active { "ws" } else { "webrtc" };
                        let codec_label = video_codec_label(codec);
                        let raw_len = frame.raw().len();
                        metrics::counter!(
                            "molcajete_sunshine_frames_total",
                            "kind" => "video",
                            "transport" => transport,
                            "codec" => codec_label,
                        )
                        .increment(1);
                        metrics::counter!(
                            "molcajete_sunshine_bytes_total",
                            "kind" => "video",
                            "transport" => transport,
                        )
                        .increment(raw_len as u64);
                        metrics::histogram!(
                            "molcajete_sunshine_video_frame_bytes",
                            "codec" => codec_label,
                        )
                        .record(raw_len as f64);

                        if ws_fallback_active {
                            let bytes = encode_video_frame(&frame, codec);
                            if ws_tx.send(Message::Binary(bytes)).await.is_err() {
                                break;
                            }
                        } else if let Some(sess) = &rtc_session
                            && let Err(err) = sess.write_video(&frame).await
                        {
                            debug!(session_id = %session_id, error = %err, "WebRTC write_video error");
                        }
                    }
                    Ok(Some(StreamEvent::AudioFrame(frame))) => {
                        if !opts.audio {
                            continue;
                        }
                        let transport = if ws_fallback_active { "ws" } else { "webrtc" };
                        metrics::counter!(
                            "molcajete_sunshine_frames_total",
                            "kind" => "audio",
                            "transport" => transport,
                            "codec" => "opus",
                        )
                        .increment(1);
                        metrics::counter!(
                            "molcajete_sunshine_bytes_total",
                            "kind" => "audio",
                            "transport" => transport,
                        )
                        .increment(frame.buffer.len() as u64);

                        if ws_fallback_active {
                            let bytes = encode_audio_frame(&frame);
                            if ws_tx.send(Message::Binary(bytes)).await.is_err() {
                                break;
                            }
                        } else if let Some(sess) = &rtc_session
                            && let Err(err) = sess.write_audio(&frame).await
                        {
                            debug!(session_id = %session_id, error = %err, "WebRTC write_audio error");
                        }
                    }
                    Ok(Some(StreamEvent::Disconnected(reason))) => {
                        info!(session_id = %session_id, reason = %reason, "host disconnected");
                        let _ = send_json(&mut ws_tx, &ServerToClientMessage::Status {
                            kind: "disconnected",
                            title: Some("Host disconnected".to_string()),
                            detail: Some(reason),
                        }).await;
                        break;
                    }
                    Ok(None) => break,
                    Err(err) => {
                        session_metrics.set_outcome("stream_error");
                        warn!(session_id = %session_id, error = %err, "Moonlight stream error");
                        let _ = send_json(&mut ws_tx, &ServerToClientMessage::Error {
                            message: err.to_string(),
                        }).await;
                        break;
                    }
                }
            }
        }
    }

    if let Some(sess) = rtc_session.take() {
        sess.close().await;
    }
    engine.shutdown().await;
    state.sessions.finish(&session_id).await;
    info!(session_id = %session_id, "Sunshine session closed");
}

fn forward_input(
    engine: &mut MoonlightRustEngine,
    session_id: &str,
    source: &'static str,
    read_only: bool,
    input_msg: InputMessage,
) {
    if read_only {
        return;
    }
    metrics::counter!("molcajete_sunshine_input_events_total", "source" => source).increment(1);
    if let Err(err) = engine.send_input(input_msg) {
        warn!(session_id = %session_id, source = %source, error = %err, "failed to send input");
    }
}

struct SessionGuard {
    started_at: Instant,
    outcome: &'static str,
}

impl SessionGuard {
    fn new() -> Self {
        metrics::gauge!("molcajete_sunshine_sessions_active").increment(1.0);
        Self {
            started_at: Instant::now(),
            outcome: "closed",
        }
    }

    fn set_outcome(&mut self, outcome: &'static str) {
        self.outcome = outcome;
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        metrics::gauge!("molcajete_sunshine_sessions_active").decrement(1.0);
        metrics::counter!("molcajete_sunshine_sessions_total", "outcome" => self.outcome)
            .increment(1);
        metrics::histogram!("molcajete_sunshine_session_duration_seconds")
            .record(self.started_at.elapsed().as_secs_f64());
    }
}

fn video_codec_label(codec: VideoFormat) -> &'static str {
    match codec {
        VideoFormat::H264 | VideoFormat::H264High8_444 => "h264",
        VideoFormat::H265
        | VideoFormat::H265Main10
        | VideoFormat::H265Rext8_444
        | VideoFormat::H265Rext10_444 => "h265",
        VideoFormat::Av1Main8
        | VideoFormat::Av1Main10
        | VideoFormat::Av1High8_444
        | VideoFormat::Av1High10_444 => "av1",
    }
}

async fn wait_for_hello(
    ws_rx: &mut futures_util::stream::SplitStream<WebSocket>,
) -> Option<(u32, u32)> {
    while let Some(item) = ws_rx.next().await {
        match item {
            Ok(Message::Text(text)) => {
                if let Ok(ClientToServerMessage::Hello { width, height, .. }) =
                    serde_json::from_str::<ClientToServerMessage>(&text)
                {
                    return Some((width, height));
                }
            }
            Ok(Message::Close(_)) | Err(_) => return None,
            _ => {}
        }
    }
    None
}

fn encode_video_frame(
    frame: &moonlight_common::stream::proto::video::frame::OwnedVideoFrame,
    codec: VideoFormat,
) -> axum::body::Bytes {
    let parsed = frame.as_ref();
    let mut flags = 0u8;
    if parsed.parsed_frame_type == FrameType::Idr {
        flags |= VIDEO_FLAG_KEYFRAME;
    }
    if matches!(
        codec,
        VideoFormat::H265
            | VideoFormat::H265Main10
            | VideoFormat::H265Rext8_444
            | VideoFormat::H265Rext10_444
    ) {
        flags |= VIDEO_FLAG_HEVC;
    }
    let ts_us = frame.metadata().timestamp.as_micros() as u64;
    let raw = frame.raw();
    let mut buf = BytesMut::with_capacity(10 + raw.len());
    buf.put_u8(MEDIA_FRAME_VIDEO);
    buf.put_u8(flags);
    buf.put_u64(ts_us);
    buf.extend_from_slice(raw);
    buf.freeze()
}

fn encode_audio_frame(
    frame: &moonlight_common::stream::audio::AudioFrame<bytes::Bytes>,
) -> axum::body::Bytes {
    let ts_us = frame.timestamp.as_micros() as u64;
    let mut buf = BytesMut::with_capacity(9 + frame.buffer.len());
    buf.put_u8(MEDIA_FRAME_AUDIO);
    buf.put_u64(ts_us);
    buf.extend_from_slice(&frame.buffer);
    buf.freeze()
}

fn coalesce_input_batch(messages: Vec<InputMessage>) -> Vec<InputMessage> {
    let mut out: Vec<InputMessage> = Vec::with_capacity(messages.len());
    for msg in messages {
        match msg {
            InputMessage::Mr { dx, dy } => {
                if let Some(InputMessage::Mr {
                    dx: prev_dx,
                    dy: prev_dy,
                }) = out.last_mut()
                {
                    let sum_x = (i32::from(*prev_dx) + i32::from(dx))
                        .clamp(i32::from(i16::MIN), i32::from(i16::MAX))
                        as i16;
                    let sum_y = (i32::from(*prev_dy) + i32::from(dy))
                        .clamp(i32::from(i16::MIN), i32::from(i16::MAX))
                        as i16;
                    if sum_x == 0 && sum_y == 0 {
                        out.pop();
                    } else {
                        *prev_dx = sum_x;
                        *prev_dy = sum_y;
                    }
                } else if dx != 0 || dy != 0 {
                    out.push(InputMessage::Mr { dx, dy });
                }
            }
            InputMessage::Ma { x, y, w, h } => {
                if let Some(last @ InputMessage::Ma { .. }) = out.last_mut() {
                    *last = InputMessage::Ma { x, y, w, h };
                } else {
                    out.push(InputMessage::Ma { x, y, w, h });
                }
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesce_input_batch_merges_adjacent_mouse_moves_around_clicks() {
        let batch = vec![
            InputMessage::Mr { dx: 10, dy: -5 },
            InputMessage::Mr { dx: -10, dy: 5 },
            InputMessage::Mr { dx: 7, dy: 3 },
            InputMessage::Mr { dx: 4, dy: -2 },
            InputMessage::Mb {
                action: "d".to_string(),
                btn: 1,
            },
            InputMessage::Mr { dx: 2, dy: 1 },
            InputMessage::Ma {
                x: 10,
                y: 20,
                w: 1920,
                h: 1080,
            },
            InputMessage::Ma {
                x: 30,
                y: 40,
                w: 1920,
                h: 1080,
            },
        ];

        let coalesced = coalesce_input_batch(batch);
        assert_eq!(coalesced.len(), 4);
        assert!(matches!(coalesced[0], InputMessage::Mr { dx: 11, dy: 1 }));
        assert!(matches!(coalesced[1], InputMessage::Mb { btn: 1, .. }));
        assert!(matches!(coalesced[2], InputMessage::Mr { dx: 2, dy: 1 }));
        assert!(matches!(
            coalesced[3],
            InputMessage::Ma {
                x: 30,
                y: 40,
                w: 1920,
                h: 1080
            }
        ));
    }
}
