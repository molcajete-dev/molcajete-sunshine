use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use rust_embed::Embed;
use serde::Serialize;

use crate::manifest::{PluginManifest, build_manifest};
use crate::session::{CreateSessionError, CreateSessionRequest, SessionStore};
use crate::sunshine::{ActionRequest, ActionResponse, PairJobStore, handle_fetch_apps};
use crate::webrtc_bridge::WebRtcContext;
use crate::ws::ws_handler;

#[derive(Embed)]
#[folder = "web/dist"]
struct ClientAssets;

/// Shared application state injected into Axum handlers.
#[derive(Clone)]
pub struct AppState {
    pub shared_secret: Option<String>,
    pub manifest: PluginManifest,
    pub sessions: SessionStore,
    pub pair_jobs: PairJobStore,
    pub webrtc: Option<WebRtcContext>,
}

impl AppState {
    pub fn new(shared_secret: Option<String>, webrtc: Option<WebRtcContext>) -> Arc<Self> {
        Arc::new(Self {
            shared_secret,
            manifest: build_manifest(),
            sessions: SessionStore::default(),
            pair_jobs: PairJobStore::default(),
            webrtc,
        })
    }
}

/// Build the full Axum router for `molcajete-sunshine`.
pub fn build_router(state: Arc<AppState>) -> Router {
    let protected = Router::new()
        .route("/manifest.json", get(get_manifest))
        .route("/internal/sessions", post(create_session))
        .route("/internal/sessions/{session_id}", delete(delete_session))
        .route("/internal/actions/{action_id}", post(run_action))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_shared_secret,
        ));

    Router::new()
        .route("/healthz", get(healthz))
        .route("/ws", get(ws_handler))
        .route("/client", get(client_index))
        .route("/client/", get(client_index))
        .route("/client/{*path}", get(client_asset))
        .merge(protected)
        .with_state(state)
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

fn error_response(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(ErrorBody { error: msg.into() })).into_response()
}

async fn require_shared_secret(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let Some(expected) = state.shared_secret.as_deref() else {
        return next.run(req).await;
    };

    let token = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));

    match token {
        Some(provided) if constant_time_eq(provided.as_bytes(), expected.as_bytes()) => {
            next.run(req).await
        }
        _ => error_response(StatusCode::UNAUTHORIZED, "Invalid or missing bearer token"),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn healthz() -> StatusCode {
    StatusCode::OK
}

async fn get_manifest(State(state): State<Arc<AppState>>) -> Json<PluginManifest> {
    Json(state.manifest.clone())
}

async fn create_session(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateSessionRequest>,
) -> Response {
    match state.sessions.create(req).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err @ CreateSessionError::UnsupportedProtocol(_)) => {
            error_response(StatusCode::BAD_REQUEST, err.to_string())
        }
        Err(
            err @ (CreateSessionError::MissingHostname
            | CreateSessionError::NotPaired
            | CreateSessionError::InvalidCredentials(_)),
        ) => error_response(StatusCode::BAD_REQUEST, err.to_string()),
    }
}

async fn delete_session(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> StatusCode {
    state.sessions.end(&session_id).await;
    StatusCode::NO_CONTENT
}

async fn run_action(
    State(state): State<Arc<AppState>>,
    Path(action_id): Path<String>,
    Json(req): Json<ActionRequest>,
) -> Response {
    if req.protocol != "sunshine" {
        return (
            StatusCode::BAD_REQUEST,
            Json(ActionResponse::failed(format!(
                "Unsupported protocol: {}",
                req.protocol
            ))),
        )
            .into_response();
    }

    match action_id.as_str() {
        "pair" => (
            StatusCode::OK,
            Json(state.pair_jobs.handle_pair(&req).await),
        )
            .into_response(),
        "fetch-apps" => (StatusCode::OK, Json(handle_fetch_apps(&req).await)).into_response(),
        _ => error_response(
            StatusCode::NOT_FOUND,
            format!("Unknown setup action: {action_id}"),
        ),
    }
}

async fn client_index() -> Response {
    serve_asset("index.html")
}

async fn client_asset(Path(path): Path<String>) -> Response {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty() {
        return serve_asset("index.html");
    }
    serve_asset(trimmed)
}

fn serve_asset(path: &str) -> Response {
    let Some(file) = ClientAssets::get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = mime_guess::from_path(path)
        .first_or_octet_stream()
        .essence_str()
        .to_string();
    let mut resp = Response::new(axum::body::Body::from(file.data.into_owned()));
    if let Ok(ct) = HeaderValue::from_str(&mime) {
        resp.headers_mut().insert(CONTENT_TYPE, ct);
    }
    if path == "index.html" {
        resp.headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use moonlight_common::crypto::rustcrypto::RustCryptoBackend;
    use moonlight_common::http::pair::PairingCryptoBackend;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::session::SessionRestrictions;
    use crate::sunshine::{InputMessage, MappedInput};

    fn test_app(secret: Option<&str>) -> Router {
        build_router(AppState::new(secret.map(str::to_string), None))
    }

    async fn read_json(resp: Response) -> Value {
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn manifest_enforces_shared_secret_and_matches_schema() {
        let app = test_app(Some("top-secret"));

        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/manifest.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let wrong = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/manifest.json")
                    .header(AUTHORIZATION, "Bearer wrong")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

        let ok = app
            .oneshot(
                Request::builder()
                    .uri("/manifest.json")
                    .header(AUTHORIZATION, "Bearer top-secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let body = read_json(ok).await;
        assert_eq!(body["apiVersion"], 1);
        assert_eq!(body["id"], "sunshine");
        assert_eq!(body["protocols"][0]["id"], "sunshine");
        assert_eq!(
            body["protocols"][0]["client"]["entryPath"],
            "/client/index.html"
        );
        assert_eq!(
            body["protocols"][0]["secretParameters"],
            json!(["client-cert", "client-key", "server-cert", "unique-id"])
        );
    }

    #[tokio::test]
    async fn internal_sessions_reject_unpaired_and_issue_tokens_for_paired() {
        let state = AppState::new(None, None);
        let app = build_router(Arc::clone(&state));

        let unpaired = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/internal/sessions")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "sessionId": "s-1",
                            "user": { "id": "u-1", "username": "alice" },
                            "connection": {
                                "id": "c-1",
                                "name": "Gaming PC",
                                "protocol": "sunshine",
                                "parameters": { "hostname": "192.168.1.50" }
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unpaired.status(), StatusCode::BAD_REQUEST);

        let crypto = RustCryptoBackend;
        let (cert, key) = crypto.generate_client_identity().unwrap();
        let (server_cert, _) = crypto.generate_client_identity().unwrap();

        let created = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/internal/sessions")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "sessionId": "s-2",
                            "user": { "id": "u-1", "username": "alice" },
                            "connection": {
                                "id": "c-1",
                                "name": "Gaming PC",
                                "protocol": "sunshine",
                                "parameters": {
                                    "hostname": "192.168.1.50",
                                    "client-cert": cert.to_pem().to_string(),
                                    "client-key": key.to_pem().to_string(),
                                    "server-cert": server_cert.to_pem().to_string(),
                                }
                            },
                            "restrictions": { "readOnly": true }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::OK);
        let json = read_json(created).await;
        let token = json["token"].as_str().unwrap().to_string();
        assert_eq!(
            json["clientPath"],
            format!("/client/index.html?session={token}")
        );

        let spec = state.sessions.consume_token(&token).await.unwrap();
        assert!(spec.restrictions.read_only);
        assert!(state.sessions.consume_token(&token).await.is_none());

        let del = app
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri("/internal/sessions/s-2")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn setup_actions_validate_action_id_and_hostname() {
        let app = test_app(None);

        let unknown = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/internal/actions/unknown")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "protocol": "sunshine", "parameters": {} }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

        let pair_missing_host = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/internal/actions/pair")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "protocol": "sunshine", "parameters": {} }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pair_missing_host.status(), StatusCode::OK);
        let body = read_json(pair_missing_host).await;
        assert_eq!(body["status"], "failed");
    }

    #[tokio::test]
    async fn client_index_serves_embedded_html() {
        let app = test_app(None);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/client/index.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            resp.headers()
                .get(CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        assert_eq!(
            resp.headers().get(CACHE_CONTROL).unwrap().to_str().unwrap(),
            "no-store"
        );
    }

    #[test]
    fn input_mapping_translates_keyboard_mouse_and_gamepad() {
        let key: InputMessage = serde_json::from_str(r#"{"k":"kd","vk":65,"mod":3}"#).unwrap();
        assert!(matches!(key.into_mapped(), MappedInput::Event(_)));

        let mouse: InputMessage = serde_json::from_str(r#"{"k":"mr","dx":12,"dy":-4}"#).unwrap();
        assert!(matches!(mouse.into_mapped(), MappedInput::Event(_)));

        let pad: InputMessage = serde_json::from_str(
            r#"{"k":"gs","pad":0,"btns":4096,"lt":0.5,"rt":1.0,"lx":0.25,"ly":-0.5,"rx":0.0,"ry":0.0}"#,
        )
        .unwrap();
        assert!(matches!(pad.into_mapped(), MappedInput::Event(_)));

        let bad_pad: InputMessage = serde_json::from_str(r#"{"k":"gc","pad":20}"#).unwrap();
        assert!(matches!(bad_pad.into_mapped(), MappedInput::Ignore));

        let restrictions = SessionRestrictions {
            read_only: true,
            ..Default::default()
        };
        assert!(restrictions.read_only);
        let _empty: HashMap<String, String> = HashMap::new();
    }
}
