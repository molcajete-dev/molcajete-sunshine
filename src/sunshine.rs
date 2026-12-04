use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use moonlight_common::crypto::rustcrypto::RustCryptoBackend;
use moonlight_common::high::tokio::MoonlightHost;
use moonlight_common::http::pair::{PairPin, PairingCryptoBackend};
use moonlight_common::http::{ClientIdentifier, ClientSecret, DEFAULT_HTTP_PORT, ServerIdentifier};
use moonlight_common::stream::audio::{AudioConfig, AudioFrame};
use moonlight_common::stream::control::{
    ActiveGamepads, ControllerButtons, ControllerCapabilities, ControllerType, KeyAction, KeyCode,
    KeyFlags, KeyModifiers, MouseButton, MouseButtonAction,
};
use moonlight_common::stream::proto::MoonlightStreamSetup;
use moonlight_common::stream::proto::audio::stream::AudioStreamEvent;
use moonlight_common::stream::proto::control::input_batcher::ClientInputEvent;
use moonlight_common::stream::proto::control::packet::ControlPacket;
use moonlight_common::stream::proto::control::stream::ControlStreamEvent;
use moonlight_common::stream::proto::video::frame::OwnedVideoFrame;
use moonlight_common::stream::proto::video::stream::VideoStreamEvent;
use moonlight_common::stream::tokio::{MoonlightStream, MoonlightStreamEvent};
use moonlight_common::stream::video::{
    ColorRange, ColorSpace, VideoCapabilities, VideoFormat, VideoFormats,
};
use moonlight_common::stream::{
    AesIv, AesKey, EncryptionFlags, MoonlightStreamSettings, StreamingConfig,
};
use moonlight_common::{App, AppId};
use pem::Pem;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::http_client::SunshineHttpClient;
use crate::manifest::SelectOption;

const PAIR_JOB_TTL: Duration = Duration::from_secs(180);

/// Parsed RSA identity and pinned Sunshine server certificate stored in gateway secrets.
#[derive(Debug, Clone)]
pub struct PairedIdentity {
    pub client_cert: String,
    pub client_key: String,
    pub server_cert: String,
    pub unique_id: Option<String>,
}

pub struct ParsedIdentity {
    pub client_cert: ClientIdentifier,
    pub client_key: ClientSecret,
    pub server_cert: ServerIdentifier,
    pub unique_id: Option<String>,
}

impl PairedIdentity {
    pub fn from_parameters(params: &HashMap<String, String>) -> anyhow::Result<Self> {
        let client_cert = params
            .get("client-cert")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("missing client-cert"))?;
        let client_key = params
            .get("client-key")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("missing client-key"))?;
        let server_cert = params
            .get("server-cert")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("missing server-cert"))?;
        let unique_id = params
            .get("unique-id")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Ok(Self {
            client_cert,
            client_key,
            server_cert,
            unique_id,
        })
    }

    pub fn parse(&self) -> anyhow::Result<ParsedIdentity> {
        let client_pem = Pem::from_str(&self.client_cert).context("invalid client-cert PEM")?;
        let key_pem = Pem::from_str(&self.client_key).context("invalid client-key PEM")?;
        let server_pem = Pem::from_str(&self.server_cert).context("invalid server-cert PEM")?;
        Ok(ParsedIdentity {
            client_cert: ClientIdentifier::from_pem(client_pem),
            client_key: ClientSecret::from_pem(key_pem),
            server_cert: ServerIdentifier::from_pem(server_pem),
            unique_id: self.unique_id.clone(),
        })
    }
}

/// Transport mode configured on the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportPreference {
    Auto,
    Webrtc,
    Ws,
}

/// Codec preference configured on the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CodecPreference {
    H264,
    Hevc,
}

/// Mouse behavior configured on the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseMode {
    Relative,
    Absolute,
}

/// Resolved Sunshine streaming configuration for a single session.
#[derive(Debug, Clone)]
pub struct StreamOptions {
    pub hostname: String,
    pub port: u16,
    pub app_id: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: CodecPreference,
    pub transport: TransportPreference,
    pub mouse_mode: MouseMode,
    pub gamepad: bool,
    pub audio: bool,
    pub quit_app_on_exit: bool,
    pub identity: PairedIdentity,
}

impl StreamOptions {
    pub fn from_parameters(
        params: &HashMap<String, String>,
        viewport_width: u32,
        viewport_height: u32,
    ) -> anyhow::Result<Self> {
        let hostname = params
            .get("hostname")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("missing hostname parameter"))?;
        let port = params
            .get("port")
            .and_then(|s| s.trim().parse::<u16>().ok())
            .filter(|&p| p > 0)
            .unwrap_or(DEFAULT_HTTP_PORT);
        let app_id = params
            .get("app-id")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<u32>().ok());

        let (width, height) = resolve_resolution(
            params.get("resolution").map(String::as_str),
            viewport_width,
            viewport_height,
        );
        let fps = params
            .get("fps")
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map(|v| v.clamp(15, 240))
            .unwrap_or(60);
        let bitrate_mbps = params
            .get("bitrate")
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map(|v| v.clamp(1, 200))
            .unwrap_or(20);
        let codec = match params
            .get("codec")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("hevc" | "h265") => CodecPreference::Hevc,
            _ => CodecPreference::H264,
        };
        let transport = match params
            .get("transport")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("webrtc") => TransportPreference::Webrtc,
            Some("ws" | "websocket") => TransportPreference::Ws,
            _ => TransportPreference::Auto,
        };
        let mouse_mode = match params
            .get("mouse-mode")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("absolute") => MouseMode::Absolute,
            _ => MouseMode::Relative,
        };
        let gamepad = parse_bool(params.get("gamepad"), true);
        let audio = parse_bool(params.get("audio"), true);
        let quit_app_on_exit = parse_bool(params.get("quit-app-on-exit"), false);
        let identity = PairedIdentity::from_parameters(params)?;

        Ok(Self {
            hostname,
            port,
            app_id,
            width,
            height,
            fps,
            bitrate_kbps: bitrate_mbps * 1000,
            codec,
            transport,
            mouse_mode,
            gamepad,
            audio,
            quit_app_on_exit,
            identity,
        })
    }
}

fn parse_bool(val: Option<&String>, default: bool) -> bool {
    match val.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("true" | "1" | "yes" | "on") => true,
        Some("false" | "0" | "no" | "off") => false,
        _ => default,
    }
}

fn resolve_resolution(raw: Option<&str>, vw: u32, vh: u32) -> (u32, u32) {
    if let Some(spec) = raw.map(str::trim).filter(|s| !s.is_empty() && *s != "auto")
        && let Some((w_str, h_str)) = spec.split_once('x')
        && let (Ok(w), Ok(h)) = (w_str.parse::<u32>(), h_str.parse::<u32>())
        && w >= 640
        && h >= 480
    {
        return (even_dim(w.min(3840)), even_dim(h.min(2160)));
    }
    let w = even_dim(vw.clamp(640, 3840));
    let h = even_dim(vh.clamp(480, 2160));
    (w, h)
}

fn even_dim(v: u32) -> u32 {
    v & !1
}

/// Input command serialized from WebRTC DataChannels or WebSocket fallback.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum InputMessage {
    /// Key down.
    Kd { vk: i16, r#mod: u8 },
    /// Key up.
    Ku { vk: i16, r#mod: u8 },
    /// Relative mouse move.
    Mr { dx: i16, dy: i16 },
    /// Absolute mouse position.
    Ma { x: i16, y: i16, w: i16, h: i16 },
    /// Mouse button press/release.
    Mb { action: String, btn: u8 },
    /// Mouse wheel scroll.
    Ms { dx: i16, dy: i16 },
    /// Controller connected.
    Gc { pad: u8 },
    /// Controller state snapshot.
    Gs {
        pad: u8,
        btns: u32,
        lt: f32,
        rt: f32,
        lx: f32,
        ly: f32,
        rx: f32,
        ry: f32,
    },
    /// Controller disconnected.
    Gd { pad: u8 },
    /// Client asks host for a fresh IDR frame.
    Idr,
}

/// Converted action from a browser [`InputMessage`].
#[derive(Debug, Clone)]
pub enum MappedInput {
    Event(ClientInputEvent),
    RequestIdr,
    Ignore,
}

impl InputMessage {
    pub fn into_mapped(self) -> MappedInput {
        match self {
            InputMessage::Kd { vk, r#mod } => MappedInput::Event(ClientInputEvent::Keyboard {
                action: KeyAction::Down,
                flags: KeyFlags::empty(),
                key_code: KeyCode(vk),
                modifiers: map_modifiers(r#mod),
            }),
            InputMessage::Ku { vk, r#mod } => MappedInput::Event(ClientInputEvent::Keyboard {
                action: KeyAction::Up,
                flags: KeyFlags::empty(),
                key_code: KeyCode(vk),
                modifiers: map_modifiers(r#mod),
            }),
            InputMessage::Mr { dx, dy } => {
                MappedInput::Event(ClientInputEvent::MouseMoveRelative {
                    delta_x: dx,
                    delta_y: dy,
                })
            }
            InputMessage::Ma { x, y, w, h } => {
                if w <= 0 || h <= 0 {
                    return MappedInput::Ignore;
                }
                MappedInput::Event(ClientInputEvent::MouseMoveAbsolute {
                    x: x.clamp(0, w),
                    y: y.clamp(0, h),
                    reference_width: w,
                    reference_height: h,
                })
            }
            InputMessage::Mb { action, btn } => {
                let Some(button) = map_mouse_button(btn) else {
                    return MappedInput::Ignore;
                };
                let action = match action.as_str() {
                    "d" | "down" => MouseButtonAction::Press,
                    "u" | "up" => MouseButtonAction::Release,
                    _ => return MappedInput::Ignore,
                };
                MappedInput::Event(ClientInputEvent::MouseButton { action, button })
            }
            InputMessage::Ms { dx, dy } => {
                if dy != 0 {
                    MappedInput::Event(ClientInputEvent::MouseScrollVertical { scroll_y: dy })
                } else if dx != 0 {
                    MappedInput::Event(ClientInputEvent::MouseScrollHorizontal { scroll_x: dx })
                } else {
                    MappedInput::Ignore
                }
            }
            InputMessage::Gc { pad } => {
                if pad >= 16 {
                    return MappedInput::Ignore;
                }
                MappedInput::Event(ClientInputEvent::ControllerConnect {
                    controller_number: pad,
                    ty: ControllerType::Xbox,
                    capabilities: ControllerCapabilities::ANALOG_TRIGGERS
                        | ControllerCapabilities::RUMBLE,
                    supported_buttons: ControllerButtons::from_bits_truncate(0xFFFF),
                })
            }
            InputMessage::Gs {
                pad,
                btns,
                lt,
                rt,
                lx,
                ly,
                rx,
                ry,
            } => {
                if pad >= 16 {
                    return MappedInput::Ignore;
                }
                MappedInput::Event(ClientInputEvent::ControllerState {
                    controller_number: pad,
                    pressed_buttons: ControllerButtons::from_bits_truncate(btns),
                    left_trigger: lt.clamp(0.0, 1.0),
                    right_trigger: rt.clamp(0.0, 1.0),
                    left_stick_x: lx.clamp(-1.0, 1.0),
                    left_stick_y: ly.clamp(-1.0, 1.0),
                    right_stick_x: rx.clamp(-1.0, 1.0),
                    right_stick_y: ry.clamp(-1.0, 1.0),
                })
            }
            InputMessage::Gd { pad } => {
                if pad >= 16 {
                    return MappedInput::Ignore;
                }
                MappedInput::Event(ClientInputEvent::ControllerDisconnect {
                    controller_number: pad,
                })
            }
            InputMessage::Idr => MappedInput::RequestIdr,
        }
    }
}

fn map_modifiers(bits: u8) -> KeyModifiers {
    let mut m = KeyModifiers::empty();
    if bits & 0x01 != 0 {
        m |= KeyModifiers::SHIFT;
    }
    if bits & 0x02 != 0 {
        m |= KeyModifiers::CTRL;
    }
    if bits & 0x04 != 0 {
        m |= KeyModifiers::ALT;
    }
    if bits & 0x08 != 0 {
        m |= KeyModifiers::META;
    }
    if bits & 0x10 != 0 {
        m |= KeyModifiers::EXTENDED;
    }
    m
}

fn map_mouse_button(btn: u8) -> Option<MouseButton> {
    match btn {
        1 => Some(MouseButton::Left),
        2 => Some(MouseButton::Middle),
        3 => Some(MouseButton::Right),
        4 => Some(MouseButton::X1),
        5 => Some(MouseButton::X2),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Gateway setup action payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionRequest {
    pub protocol: String,
    #[serde(default)]
    pub parameters: HashMap<String, String>,
    #[serde(default)]
    pub continuation: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionResponse {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continuation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set_parameters: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_options: Option<HashMap<String, Vec<SelectOption>>>,
}

impl ActionResponse {
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            status: "failed",
            message: Some(message.into()),
            code: None,
            continuation: None,
            poll_interval_ms: None,
            set_parameters: None,
            field_options: None,
        }
    }
}

enum PairJobState {
    Pending {
        pin: String,
        created_at: Instant,
    },
    Completed {
        identity: PairedIdentity,
        apps: Vec<SelectOption>,
        created_at: Instant,
    },
    Failed {
        message: String,
        created_at: Instant,
    },
}

/// Manages async Sunshine PIN pairing jobs started by `POST /internal/actions/pair`.
#[derive(Clone, Default)]
pub struct PairJobStore {
    jobs: Arc<Mutex<HashMap<String, PairJobState>>>,
}

impl PairJobStore {
    pub async fn handle_pair(&self, req: &ActionRequest) -> ActionResponse {
        if let Some(job_id) = req.continuation.as_deref() {
            return self.poll(job_id).await;
        }

        let Some(hostname) = req
            .parameters
            .get("hostname")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            return ActionResponse::failed("Enter the Sunshine hostname before pairing.");
        };

        let port = req
            .parameters
            .get("port")
            .and_then(|s| s.trim().parse::<u16>().ok())
            .filter(|&p| p > 0)
            .unwrap_or(DEFAULT_HTTP_PORT);

        let crypto = RustCryptoBackend;
        let Ok((client_cert, client_key)) = crypto.generate_client_identity() else {
            return ActionResponse::failed("Failed to generate RSA client identity.");
        };
        let Ok(pin) = PairPin::new_random(&crypto) else {
            return ActionResponse::failed("Failed to generate random PIN.");
        };

        let pin_str = pin.to_string();
        let unique_id = uuid::Uuid::new_v4().simple().to_string();
        let job_id = uuid::Uuid::new_v4().to_string();

        {
            let mut jobs = self.jobs.lock().await;
            jobs.insert(
                job_id.clone(),
                PairJobState::Pending {
                    pin: pin_str.clone(),
                    created_at: Instant::now(),
                },
            );
        }

        let jobs_ref = self.jobs.clone();
        let job_id_bg = job_id.clone();
        let host_bg = hostname.clone();
        let uid_bg = unique_id.clone();

        tokio::spawn(async move {
            let outcome = run_pairing(host_bg, port, uid_bg, client_cert, client_key, pin).await;
            let mut jobs = jobs_ref.lock().await;
            if let Some(slot) = jobs.get_mut(&job_id_bg) {
                *slot = match outcome {
                    Ok((identity, apps)) => PairJobState::Completed {
                        identity,
                        apps,
                        created_at: Instant::now(),
                    },
                    Err(err) => PairJobState::Failed {
                        message: format!("Pairing failed: {err}"),
                        created_at: Instant::now(),
                    },
                };
            }
        });

        ActionResponse {
            status: "pending",
            message: Some(format!(
                "Enter PIN {pin_str} in the Sunshine web UI (PIN tab) for {hostname}:{port}."
            )),
            code: Some(pin_str),
            continuation: Some(job_id),
            poll_interval_ms: Some(1500),
            set_parameters: None,
            field_options: None,
        }
    }

    async fn poll(&self, job_id: &str) -> ActionResponse {
        let mut jobs = self.jobs.lock().await;
        match jobs.get(job_id) {
            None => ActionResponse::failed("Pairing job expired or was not found."),
            Some(PairJobState::Pending { pin, .. }) => ActionResponse {
                status: "pending",
                message: Some(format!(
                    "Waiting for PIN {pin} confirmation in the Sunshine web UI..."
                )),
                code: Some(pin.clone()),
                continuation: Some(job_id.to_string()),
                poll_interval_ms: Some(1500),
                set_parameters: None,
                field_options: None,
            },
            Some(PairJobState::Completed { .. }) => {
                let Some(PairJobState::Completed { identity, apps, .. }) = jobs.remove(job_id)
                else {
                    return ActionResponse::failed("Pairing state unavailable.");
                };
                let mut set_parameters = HashMap::from([
                    ("client-cert".to_string(), identity.client_cert),
                    ("client-key".to_string(), identity.client_key),
                    ("server-cert".to_string(), identity.server_cert),
                ]);
                if let Some(uid) = identity.unique_id {
                    set_parameters.insert("unique-id".to_string(), uid);
                }
                let mut field_options = HashMap::new();
                if !apps.is_empty() {
                    field_options.insert("app-id".to_string(), apps);
                }
                ActionResponse {
                    status: "completed",
                    message: Some(
                        "Paired with Sunshine host. Click Save / Create to store the encrypted credentials."
                            .to_string(),
                    ),
                    code: None,
                    continuation: None,
                    poll_interval_ms: None,
                    set_parameters: Some(set_parameters),
                    field_options: if field_options.is_empty() {
                        None
                    } else {
                        Some(field_options)
                    },
                }
            }
            Some(PairJobState::Failed { .. }) => {
                let Some(PairJobState::Failed { message, .. }) = jobs.remove(job_id) else {
                    return ActionResponse::failed("Pairing failed.");
                };
                ActionResponse::failed(message)
            }
        }
    }

    pub async fn reap_expired(&self) {
        let now = Instant::now();
        let mut jobs = self.jobs.lock().await;
        jobs.retain(|_, state| {
            let created = match state {
                PairJobState::Pending { created_at, .. }
                | PairJobState::Completed { created_at, .. }
                | PairJobState::Failed { created_at, .. } => *created_at,
            };
            now.duration_since(created) <= PAIR_JOB_TTL
        });
    }
}

async fn run_pairing(
    hostname: String,
    port: u16,
    unique_id: String,
    client_cert: ClientIdentifier,
    client_key: ClientSecret,
    pin: PairPin,
) -> anyhow::Result<(PairedIdentity, Vec<SelectOption>)> {
    let client = MoonlightHost::<SunshineHttpClient>::new(hostname, port, Some(unique_id.clone()))
        .map_err(|e| anyhow!("{e}"))?;

    client
        .pair(
            &client_cert,
            &client_key,
            "molcajete".to_string(),
            pin,
            RustCryptoBackend,
        )
        .await
        .map_err(|e| anyhow!("{e}"))?;

    let (ci, cs, si) = client
        .identity()
        .await
        .ok_or_else(|| anyhow!("missing paired identity after pairing"))?;
    let apps = match client.app_list().await {
        Ok(list) => apps_to_options(&list),
        Err(err) => {
            warn!(error = %err, "paired successfully but failed to list apps immediately");
            Vec::new()
        }
    };

    Ok((
        PairedIdentity {
            client_cert: ci.to_pem().to_string(),
            client_key: cs.to_pem().to_string(),
            server_cert: si.to_pem().to_string(),
            unique_id: Some(unique_id),
        },
        apps,
    ))
}

/// Handle `POST /internal/actions/fetch-apps`.
pub async fn handle_fetch_apps(req: &ActionRequest) -> ActionResponse {
    let Some(hostname) = req
        .parameters
        .get("hostname")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return ActionResponse::failed("Enter the Sunshine hostname first.");
    };

    let port = req
        .parameters
        .get("port")
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_HTTP_PORT);

    let identity = match PairedIdentity::from_parameters(&req.parameters) {
        Ok(id) => id,
        Err(_) => {
            return ActionResponse::failed("Host is not paired yet. Run \"Pair with host\" first.");
        }
    };

    let parsed = match identity.parse() {
        Ok(p) => p,
        Err(err) => return ActionResponse::failed(format!("Invalid paired credentials: {err}")),
    };

    let client = match MoonlightHost::<SunshineHttpClient>::new(hostname, port, parsed.unique_id) {
        Ok(c) => c,
        Err(err) => return ActionResponse::failed(format!("Failed to initialize client: {err}")),
    };

    if let Err(err) = client
        .set_identity(parsed.client_cert, parsed.client_key, parsed.server_cert)
        .await
    {
        return ActionResponse::failed(format!("Failed to apply paired identity: {err}"));
    }

    let apps = match client.app_list().await {
        Ok(list) => list,
        Err(err) => return ActionResponse::failed(format!("Failed to fetch app list: {err}")),
    };

    let options = apps_to_options(&apps);
    let count = apps.len();
    ActionResponse {
        status: "completed",
        message: Some(format!("Loaded {count} app(s) from Sunshine host.")),
        code: None,
        continuation: None,
        poll_interval_ms: None,
        set_parameters: None,
        field_options: Some(HashMap::from([("app-id".to_string(), options)])),
    }
}

fn apps_to_options(apps: &[App]) -> Vec<SelectOption> {
    let mut out = vec![SelectOption {
        value: String::new(),
        label: "Default (first app / Desktop)".to_string(),
        labels: [
            (
                "en".to_string(),
                "Default (first app / Desktop)".to_string(),
            ),
            ("ko".to_string(), "기본 (첫 번째 앱 / 데스크톱)".to_string()),
        ]
        .into_iter()
        .collect(),
    }];

    for app in apps {
        out.push(SelectOption {
            value: app.id.0.to_string(),
            label: format!("{} ({})", app.title, app.id.0),
            labels: Default::default(),
        });
    }
    out
}

// ---------------------------------------------------------------------------
// StreamEngine abstraction & moonlight-common-rust backend
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum StreamEvent {
    VideoFrame {
        frame: OwnedVideoFrame,
        codec: VideoFormat,
    },
    AudioFrame(AudioFrame<Bytes>),
    Disconnected(String),
}

pub struct StartedStream {
    pub negotiated_codec: CodecPreference,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub engine: MoonlightRustEngine,
}

pub struct MoonlightRustEngine {
    host: MoonlightHost<SunshineHttpClient>,
    stream: MoonlightStream,
    negotiated_format: VideoFormat,
    quit_app_on_exit: bool,
    pending_abs_mouse: Option<(i16, i16, i16, i16)>,
}

impl MoonlightRustEngine {
    pub async fn connect(opts: &StreamOptions) -> anyhow::Result<StartedStream> {
        let parsed = opts.identity.parse()?;
        let host = MoonlightHost::<SunshineHttpClient>::new(
            opts.hostname.clone(),
            opts.port,
            parsed.unique_id.clone(),
        )
        .map_err(|e| anyhow!("{e}"))?;

        host.set_identity(parsed.client_cert, parsed.client_key, parsed.server_cert)
            .await
            .map_err(|e| anyhow!("{e}"))?;

        let apps = host.app_list().await.map_err(|e| anyhow!("{e}"))?;
        if apps.is_empty() {
            bail!("Sunshine host reported no applications");
        }

        let target_app_id = match opts.app_id {
            Some(id) => AppId(id),
            None => {
                apps.iter()
                    .find(|a| a.title.eq_ignore_ascii_case("Desktop"))
                    .unwrap_or(&apps[0])
                    .id
            }
        };

        let supported_video_formats = match opts.codec {
            CodecPreference::Hevc => VideoFormats::H265 | VideoFormats::H264,
            CodecPreference::H264 => VideoFormats::H264,
        };

        let mut settings = MoonlightStreamSettings {
            width: opts.width,
            height: opts.height,
            fps: opts.fps,
            fps_x100: opts.fps * 100,
            bitrate: opts.bitrate_kbps,
            packet_size: 1024,
            encryption_flags: EncryptionFlags::all(),
            streaming_remotely: StreamingConfig::Auto,
            sops: true,
            hdr: false,
            supported_video_formats,
            color_space: ColorSpace::Rec709,
            color_range: ColorRange::Limited,
            local_audio_play_mode: false,
            audio_config: AudioConfig::STEREO,
            gamepads_attached: if opts.gamepad {
                ActiveGamepads::GAMEPAD_1
            } else {
                ActiveGamepads::empty()
            },
            gamepads_persist_after_disconnect: false,
            enable_mic: false,
        };

        let version = host.version().await.map_err(|e| anyhow!("{e}"))?;
        let gfe_version = host.gfe_version().await.map_err(|e| anyhow!("{e}"))?;
        let codec_support = host
            .server_codec_mode_support()
            .await
            .map_err(|e| anyhow!("{e}"))?;

        settings
            .adjust_for_server(version, &gfe_version, codec_support)
            .map_err(|e| anyhow!("{e}"))?;

        let crypto = RustCryptoBackend;
        let aes_key = AesKey::new_random(&crypto).map_err(|e| anyhow!("{e}"))?;
        let aes_iv = AesIv::new_random(&crypto).map_err(|e| anyhow!("{e}"))?;

        let config = host
            .start_stream(
                target_app_id,
                &settings,
                aes_key,
                aes_iv,
                MoonlightStreamSetup::launch_query_parameters(),
            )
            .await
            .map_err(|e| anyhow!("{e}"))?;

        let stream = MoonlightStream::connect(
            config,
            settings,
            Arc::new(crypto),
            VideoCapabilities::default(),
        )
        .await
        .map_err(|e| anyhow!("{e}"))?;

        let video_setup = stream.video_setup();
        let negotiated_codec = match video_setup.format {
            VideoFormat::H265
            | VideoFormat::H265Main10
            | VideoFormat::H265Rext8_444
            | VideoFormat::H265Rext10_444 => CodecPreference::Hevc,
            _ => CodecPreference::H264,
        };

        info!(
            width = video_setup.width,
            height = video_setup.height,
            fps = video_setup.redraw_rate,
            format = ?video_setup.format,
            "connected to Sunshine host stream"
        );

        Ok(StartedStream {
            negotiated_codec,
            width: video_setup.width,
            height: video_setup.height,
            fps: video_setup.redraw_rate,
            engine: Self {
                host,
                stream,
                negotiated_format: video_setup.format,
                quit_app_on_exit: opts.quit_app_on_exit,
                pending_abs_mouse: None,
            },
        })
    }

    pub async fn next_event(&mut self) -> anyhow::Result<Option<StreamEvent>> {
        loop {
            if !self.stream.is_alive() {
                return Ok(Some(StreamEvent::Disconnected(
                    "Sunshine host closed the control stream".to_string(),
                )));
            }
            match self.stream.drive().await {
                Ok(MoonlightStreamEvent::Video(VideoStreamEvent::OnFrame(frame))) => {
                    return Ok(Some(StreamEvent::VideoFrame {
                        frame,
                        codec: self.negotiated_format,
                    }));
                }
                Ok(MoonlightStreamEvent::Video(VideoStreamEvent::SignalIdr)) => {
                    if let Err(err) = self.stream.send_raw(ControlPacket::RequestIdr) {
                        debug!(error = %err, "failed to forward SignalIdr");
                    }
                }
                Ok(MoonlightStreamEvent::Audio(AudioStreamEvent::OnFrame(frame))) => {
                    return Ok(Some(StreamEvent::AudioFrame(frame)));
                }
                Ok(MoonlightStreamEvent::Control(ControlStreamEvent::Disconnect)) => {
                    return Ok(Some(StreamEvent::Disconnected(
                        "Remote host disconnected".to_string(),
                    )));
                }
                Ok(_) => continue,
                Err(err) => return Err(anyhow!("{err}")),
            }
        }
    }

    pub fn send_input(&mut self, msg: InputMessage) -> anyhow::Result<()> {
        match msg.into_mapped() {
            MappedInput::Event(ev) => {
                match ev {
                    ClientInputEvent::MouseMoveAbsolute {
                        x,
                        y,
                        reference_width,
                        reference_height,
                    } => {
                        self.pending_abs_mouse = Some((x, y, reference_width, reference_height));
                    }
                    ClientInputEvent::MouseMoveRelative { delta_x, delta_y } => {
                        self.pending_abs_mouse = None;
                        // Dispatch directly so relative movement stays strictly ordered with
                        // mouse button events on CHANNEL_MOUSE without batcher delay.
                        return self
                            .stream
                            .send_raw(ControlPacket::MouseMoveRelative { delta_x, delta_y })
                            .map_err(|e| anyhow!("{e}"));
                    }
                    ClientInputEvent::MouseButton { .. } => {
                        // Flush pending absolute cursor position immediately so the click does not
                        // arrive on Sunshine ahead of the 1 ms input batcher flush.
                        if let Some((x, y, reference_width, reference_height)) =
                            self.pending_abs_mouse.take()
                        {
                            self.stream
                                .send_raw(ControlPacket::MouseMoveAbsolute {
                                    x,
                                    y,
                                    unused: 0,
                                    reference_width,
                                    reference_height,
                                })
                                .map_err(|e| anyhow!("{e}"))?;
                        }
                    }
                    _ => {}
                }
                self.stream.send_input(ev).map_err(|e| anyhow!("{e}"))
            }
            MappedInput::RequestIdr => self
                .stream
                .send_raw(ControlPacket::RequestIdr)
                .map_err(|e| anyhow!("{e}")),
            MappedInput::Ignore => Ok(()),
        }
    }

    pub fn request_idr(&mut self) -> anyhow::Result<()> {
        self.stream
            .send_raw(ControlPacket::RequestIdr)
            .map_err(|e| anyhow!("{e}"))
    }

    pub async fn shutdown(mut self) {
        if let Err(err) = self.stream.disconnect() {
            debug!(error = %err, "disconnect error during shutdown");
        }
        if self.quit_app_on_exit
            && let Err(err) = self.host.cancel().await
        {
            warn!(error = %err, "failed to cancel running app on Sunshine host");
        }
    }
}
