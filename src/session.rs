use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::sunshine::PairedIdentity;

const PENDING_SESSION_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionRequest {
    pub session_id: String,
    pub user: SessionUser,
    pub connection: SessionConnection,
    #[serde(default)]
    pub restrictions: SessionRestrictions,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionUser {
    #[allow(dead_code)]
    pub id: String,
    pub username: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConnection {
    pub id: String,
    #[allow(dead_code)]
    pub name: String,
    pub protocol: String,
    #[serde(default)]
    pub parameters: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRestrictions {
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    #[allow(dead_code)]
    pub disable_copy: bool,
    #[serde(default)]
    #[allow(dead_code)]
    pub disable_paste: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionResponse {
    pub token: String,
    pub client_path: String,
}

#[derive(Debug, Clone)]
pub struct SessionSpec {
    pub session_id: String,
    pub username: String,
    pub connection_id: String,
    pub parameters: HashMap<String, String>,
    pub restrictions: SessionRestrictions,
    pub cancel: CancellationToken,
}

struct PendingEntry {
    spec: SessionSpec,
    created_at: Instant,
}

#[derive(Clone, Default)]
pub struct SessionStore {
    inner: Arc<Mutex<StoreInner>>,
}

#[derive(Default)]
struct StoreInner {
    pending_by_token: HashMap<String, PendingEntry>,
    active_by_id: HashMap<String, CancellationToken>,
    id_to_token: HashMap<String, String>,
}

#[derive(Debug, thiserror::Error)]
pub enum CreateSessionError {
    #[error("unsupported protocol: {0}")]
    UnsupportedProtocol(String),
    #[error("connection parameters must include hostname")]
    MissingHostname,
    #[error("sunshine host is not paired yet (missing client-cert, client-key, or server-cert)")]
    NotPaired,
    #[error("invalid paired credentials: {0}")]
    InvalidCredentials(String),
}

impl SessionStore {
    pub async fn create(
        &self,
        req: CreateSessionRequest,
    ) -> Result<CreateSessionResponse, CreateSessionError> {
        if req.connection.protocol != "sunshine" {
            return Err(CreateSessionError::UnsupportedProtocol(
                req.connection.protocol,
            ));
        }

        let hostname = req
            .connection
            .parameters
            .get("hostname")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or(CreateSessionError::MissingHostname)?;
        let _ = hostname;

        let identity =
            PairedIdentity::from_parameters(&req.connection.parameters).map_err(|e| {
                let msg = e.to_string();
                if msg.contains("missing") {
                    CreateSessionError::NotPaired
                } else {
                    CreateSessionError::InvalidCredentials(msg)
                }
            })?;
        // Validate PEM parsing up front before issuing the short-lived client token.
        identity
            .parse()
            .map_err(|e| CreateSessionError::InvalidCredentials(e.to_string()))?;

        let mut token_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut token_bytes);
        let token = hex::encode(token_bytes);
        let client_path = format!("/client/index.html?session={token}");

        let cancel = CancellationToken::new();
        let spec = SessionSpec {
            session_id: req.session_id.clone(),
            username: req.user.username,
            connection_id: req.connection.id,
            parameters: req.connection.parameters,
            restrictions: req.restrictions,
            cancel: cancel.clone(),
        };

        let mut inner = self.inner.lock().await;
        if let Some(old_token) = inner.id_to_token.remove(&req.session_id) {
            inner.pending_by_token.remove(&old_token);
        }
        if let Some(old_cancel) = inner.active_by_id.remove(&req.session_id) {
            old_cancel.cancel();
        }
        inner
            .id_to_token
            .insert(req.session_id.clone(), token.clone());
        inner.pending_by_token.insert(
            token.clone(),
            PendingEntry {
                spec,
                created_at: Instant::now(),
            },
        );
        inner.active_by_id.insert(req.session_id, cancel);

        Ok(CreateSessionResponse { token, client_path })
    }

    pub async fn consume_token(&self, token: &str) -> Option<SessionSpec> {
        let mut inner = self.inner.lock().await;
        let entry = inner.pending_by_token.remove(token)?;
        inner.id_to_token.remove(&entry.spec.session_id);
        if entry.created_at.elapsed() > PENDING_SESSION_TTL || entry.spec.cancel.is_cancelled() {
            inner.active_by_id.remove(&entry.spec.session_id);
            return None;
        }
        Some(entry.spec)
    }

    pub async fn end(&self, session_id: &str) {
        let mut inner = self.inner.lock().await;
        if let Some(token) = inner.id_to_token.remove(session_id) {
            inner.pending_by_token.remove(&token);
        }
        if let Some(cancel) = inner.active_by_id.remove(session_id) {
            cancel.cancel();
        }
    }

    pub async fn finish(&self, session_id: &str) {
        let mut inner = self.inner.lock().await;
        inner.active_by_id.remove(session_id);
    }

    pub async fn reap_expired(&self) {
        let now = Instant::now();
        let mut inner = self.inner.lock().await;
        let expired: Vec<(String, String)> = inner
            .pending_by_token
            .iter()
            .filter(|(_, entry)| now.duration_since(entry.created_at) > PENDING_SESSION_TTL)
            .map(|(tok, entry)| (tok.clone(), entry.spec.session_id.clone()))
            .collect();
        for (tok, sid) in expired {
            inner.pending_by_token.remove(&tok);
            inner.id_to_token.remove(&sid);
            if let Some(cancel) = inner.active_by_id.remove(&sid) {
                cancel.cancel();
            }
        }
    }
}
