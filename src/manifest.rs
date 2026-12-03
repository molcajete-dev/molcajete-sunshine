use std::collections::BTreeMap;

use serde::Serialize;

/// Gateway external protocol plugin manifest (`apiVersion: 1`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifest {
    pub api_version: u32,
    pub id: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub protocols: Vec<ProtocolManifest>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolManifest {
    pub id: &'static str,
    pub label: &'static str,
    pub labels: BTreeMap<&'static str, &'static str>,
    pub fields: Vec<FieldManifest>,
    pub secret_parameters: Vec<&'static str>,
    pub capabilities: CapabilitiesManifest,
    pub setup_actions: Vec<SetupActionManifest>,
    pub client: ClientManifest,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldManifest {
    pub name: &'static str,
    pub label: &'static str,
    pub labels: BTreeMap<&'static str, &'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<&'static str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub descriptions: BTreeMap<&'static str, &'static str>,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_value: Option<&'static str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_required: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_secret: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<SelectOption>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectOption {
    pub value: String,
    pub label: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitiesManifest {
    pub recording: bool,
    pub sharing: bool,
    pub tickets: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupActionManifest {
    pub id: &'static str,
    pub label: &'static str,
    pub labels: BTreeMap<&'static str, &'static str>,
    pub description: &'static str,
    pub descriptions: BTreeMap<&'static str, &'static str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientManifest {
    pub entry_path: &'static str,
    pub iframe_allow: Vec<&'static str>,
}

fn i18n(en: &'static str, ko: &'static str) -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([("en", en), ("ko", ko)])
}

fn opt(value: &str, en: &str, ko: &str) -> SelectOption {
    SelectOption {
        value: value.to_string(),
        label: en.to_string(),
        labels: BTreeMap::from([
            ("en".to_string(), en.to_string()),
            ("ko".to_string(), ko.to_string()),
        ]),
    }
}

/// Build the static `apiVersion: 1` plugin manifest exposed at `GET /manifest.json`.
pub fn build_manifest() -> PluginManifest {
    PluginManifest {
        api_version: 1,
        id: "sunshine",
        name: "Sunshine",
        version: env!("CARGO_PKG_VERSION"),
        protocols: vec![ProtocolManifest {
            id: "sunshine",
            label: "Sunshine",
            labels: i18n("Sunshine", "Sunshine"),
            fields: vec![
                FieldManifest {
                    name: "hostname",
                    label: "Hostname",
                    labels: i18n("Hostname", "호스트 이름"),
                    description: None,
                    descriptions: BTreeMap::new(),
                    kind: "text",
                    section: None,
                    placeholder: Some("192.168.1.50"),
                    default_value: None,
                    is_required: true,
                    is_secret: false,
                    options: Vec::new(),
                },
                FieldManifest {
                    name: "port",
                    label: "HTTP Port",
                    labels: i18n("HTTP Port", "HTTP 포트"),
                    description: None,
                    descriptions: BTreeMap::new(),
                    kind: "number",
                    section: None,
                    placeholder: Some("47989"),
                    default_value: Some("47989"),
                    is_required: false,
                    is_secret: false,
                    options: Vec::new(),
                },
                FieldManifest {
                    name: "app-id",
                    label: "Application",
                    labels: i18n("Application", "애플리케이션"),
                    description: Some("Pair and fetch apps to populate the remote app list."),
                    descriptions: i18n(
                        "Pair and fetch apps to populate the remote app list.",
                        "호스트와 페어링 후 앱 목록을 불러와 실행할 앱을 선택할 수 있습니다.",
                    ),
                    kind: "select",
                    section: None,
                    placeholder: None,
                    default_value: Some(""),
                    is_required: false,
                    is_secret: false,
                    options: vec![opt(
                        "",
                        "Default (first app / Desktop)",
                        "기본 (첫 번째 앱 / 데스크톱)",
                    )],
                },
                FieldManifest {
                    name: "resolution",
                    label: "Resolution",
                    labels: i18n("Resolution", "해상도"),
                    description: None,
                    descriptions: BTreeMap::new(),
                    kind: "select",
                    section: Some("display"),
                    placeholder: None,
                    default_value: Some("auto"),
                    is_required: false,
                    is_secret: false,
                    options: vec![
                        opt("auto", "Fit browser viewport", "브라우저 화면에 맞춤"),
                        opt("1280x720", "1280x720 (HD)", "1280x720 (HD)"),
                        opt("1920x1080", "1920x1080 (FHD)", "1920x1080 (FHD)"),
                        opt("2560x1440", "2560x1440 (QHD)", "2560x1440 (QHD)"),
                        opt("3840x2160", "3840x2160 (4K)", "3840x2160 (4K)"),
                    ],
                },
                FieldManifest {
                    name: "fps",
                    label: "Frame rate",
                    labels: i18n("Frame rate", "프레임 레이트"),
                    description: None,
                    descriptions: BTreeMap::new(),
                    kind: "select",
                    section: Some("display"),
                    placeholder: None,
                    default_value: Some("60"),
                    is_required: false,
                    is_secret: false,
                    options: vec![
                        opt("30", "30 fps", "30 fps"),
                        opt("60", "60 fps", "60 fps"),
                        opt("120", "120 fps", "120 fps"),
                    ],
                },
                FieldManifest {
                    name: "bitrate",
                    label: "Bitrate (Mbps)",
                    labels: i18n("Bitrate (Mbps)", "비트레이트 (Mbps)"),
                    description: None,
                    descriptions: BTreeMap::new(),
                    kind: "number",
                    section: Some("display"),
                    placeholder: Some("20"),
                    default_value: Some("20"),
                    is_required: false,
                    is_secret: false,
                    options: Vec::new(),
                },
                FieldManifest {
                    name: "codec",
                    label: "Video codec",
                    labels: i18n("Video codec", "비디오 코덱"),
                    description: None,
                    descriptions: BTreeMap::new(),
                    kind: "select",
                    section: Some("display"),
                    placeholder: None,
                    default_value: Some("h264"),
                    is_required: false,
                    is_secret: false,
                    options: vec![
                        opt(
                            "h264",
                            "H.264 (broadest browser support)",
                            "H.264 (최고 호환성)",
                        ),
                        opt("hevc", "HEVC / H.265", "HEVC / H.265"),
                    ],
                },
                FieldManifest {
                    name: "transport",
                    label: "Transport",
                    labels: i18n("Transport", "전송 방식"),
                    description: Some(
                        "WebRTC uses UDP; Auto falls back to WebSocket if UDP is blocked.",
                    ),
                    descriptions: i18n(
                        "WebRTC uses UDP; Auto falls back to WebSocket if UDP is blocked.",
                        "WebRTC(UDP)를 우선 시도하며, 차단된 망에서는 자동으로 WebSocket으로 전환됩니다.",
                    ),
                    kind: "select",
                    section: Some("display"),
                    placeholder: None,
                    default_value: Some("auto"),
                    is_required: false,
                    is_secret: false,
                    options: vec![
                        opt(
                            "auto",
                            "Auto (WebRTC -> WebSocket)",
                            "자동 (WebRTC -> WebSocket)",
                        ),
                        opt("webrtc", "WebRTC only (UDP)", "WebRTC 전용 (UDP)"),
                        opt("ws", "WebSocket only (TCP)", "WebSocket 전용 (TCP)"),
                    ],
                },
                FieldManifest {
                    name: "mouse-mode",
                    label: "Mouse mode",
                    labels: i18n("Mouse mode", "마우스 모드"),
                    description: None,
                    descriptions: BTreeMap::new(),
                    kind: "select",
                    section: Some("input"),
                    placeholder: None,
                    default_value: Some("relative"),
                    is_required: false,
                    is_secret: false,
                    options: vec![
                        opt(
                            "relative",
                            "Pointer lock (relative)",
                            "포인터 잠금 (상대 이동)",
                        ),
                        opt("absolute", "Absolute cursor", "절대 좌표 커서"),
                    ],
                },
                FieldManifest {
                    name: "gamepad",
                    label: "Enable gamepad",
                    labels: i18n("Enable gamepad", "게임패드 사용"),
                    description: None,
                    descriptions: BTreeMap::new(),
                    kind: "switch",
                    section: Some("input"),
                    placeholder: None,
                    default_value: Some("true"),
                    is_required: false,
                    is_secret: false,
                    options: Vec::new(),
                },
                FieldManifest {
                    name: "audio",
                    label: "Enable audio",
                    labels: i18n("Enable audio", "오디오 사용"),
                    description: None,
                    descriptions: BTreeMap::new(),
                    kind: "switch",
                    section: Some("input"),
                    placeholder: None,
                    default_value: Some("true"),
                    is_required: false,
                    is_secret: false,
                    options: Vec::new(),
                },
                FieldManifest {
                    name: "quit-app-on-exit",
                    label: "Quit app on disconnect",
                    labels: i18n("Quit app on disconnect", "세션 종료 시 호스트 앱 종료"),
                    description: Some("Send cancel to Sunshine when this molcajete session ends."),
                    descriptions: i18n(
                        "Send cancel to Sunshine when this molcajete session ends.",
                        "세션이 종료될 때 Sunshine의 실행 중인 앱을 함께 종료합니다.",
                    ),
                    kind: "switch",
                    section: Some("input"),
                    placeholder: None,
                    default_value: Some("false"),
                    is_required: false,
                    is_secret: false,
                    options: Vec::new(),
                },
            ],
            secret_parameters: vec!["client-cert", "client-key", "server-cert", "unique-id"],
            capabilities: CapabilitiesManifest {
                recording: false,
                sharing: false,
                tickets: true,
            },
            setup_actions: vec![
                SetupActionManifest {
                    id: "pair",
                    label: "Pair with host",
                    labels: i18n("Pair with host", "호스트와 페어링"),
                    description: "Generate a PIN to pair with the Sunshine host, then save the connection.",
                    descriptions: i18n(
                        "Generate a PIN to pair with the Sunshine host, then save the connection.",
                        "Sunshine 웹 UI에 입력할 PIN을 생성해 페어링합니다. 완료 후 반드시 연결을 저장하세요.",
                    ),
                },
                SetupActionManifest {
                    id: "fetch-apps",
                    label: "Fetch apps",
                    labels: i18n("Fetch apps", "앱 목록 불러오기"),
                    description: "Refresh available applications from the paired Sunshine host.",
                    descriptions: i18n(
                        "Refresh available applications from the paired Sunshine host.",
                        "페어링된 Sunshine 호스트에서 실행 가능한 앱 목록을 불러옵니다.",
                    ),
                },
            ],
            client: ClientManifest {
                entry_path: "/client/index.html",
                iframe_allow: vec![
                    "fullscreen",
                    "pointer-lock",
                    "gamepad",
                    "autoplay",
                    "clipboard-read",
                    "clipboard-write",
                ],
            },
        }],
    }
}
