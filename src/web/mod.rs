pub mod assets;

use crate::config::AppConfig;
use crate::stream::hub::StreamHub;
use crate::stream::mse_out::handle_ws_stream;
use crate::stream::webrtc_out::handle_whep_offer;
use crate::wyze::auth::{LoginStepResult, WyzeAuthClient};
use crate::wyze::devices::fetch_cameras;
use axum::extract::{Path, Request, State, WebSocketUpgrade};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};
use uuid::Uuid;

struct PendingMfa {
    api_id: String,
    api_key: String,
    email: String,
    password_hash: String,
    verification_id: String,
    created_at: Instant,
}

#[derive(Clone)]
pub struct AppState {
    pub hub: Arc<StreamHub>,
    pub cfg: Arc<AppConfig>,
    pub demo: bool,
    pending_mfa: Arc<Mutex<HashMap<String, PendingMfa>>>,
}

impl AppState {
    pub fn new(hub: Arc<StreamHub>, cfg: Arc<AppConfig>, demo: bool) -> Self {
        Self {
            hub,
            cfg,
            demo,
            pending_mfa: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

pub fn build_router(state: AppState) -> Router {
    let api = Router::new()
        .route("/api/health", get(health))
        .route("/api/auth/status", get(auth_status))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/mfa", post(auth_mfa))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/cameras", get(list_cameras))
        .route("/api/whep/:camera_id", post(whep_handler))
        .route("/api/ws/:camera_id", get(ws_handler))
        .fallback(assets::static_handler)
        .with_state(state.clone());

    api.layer(middleware::from_fn_with_state(state, basic_auth_middleware))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
}

async fn basic_auth_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let (Some(user), Some(pass)) = (
        state.cfg.server.auth_username.as_deref(),
        state.cfg.server.auth_password.as_deref(),
    ) else {
        return next.run(req).await;
    };

    if req.uri().path() == "/api/health" {
        return next.run(req).await;
    }

    let expected = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
    let authorized = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Basic "))
        .map(|token| token == expected)
        .unwrap_or(false);

    if authorized {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"WyzeWatcher\"")],
            "Unauthorized",
        )
            .into_response()
    }
}

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok" }))
}

#[derive(Serialize)]
struct AuthStatusResponse {
    authenticated: bool,
    demo: bool,
    camera_count: usize,
    has_api_id: bool,
}

async fn auth_status(State(state): State<AppState>) -> impl IntoResponse {
    let camera_count = state.hub.camera_count().await;
    let authenticated = state.demo || state.cfg.has_token_cache() || camera_count > 0;
    Json(AuthStatusResponse {
        authenticated,
        demo: state.demo,
        camera_count,
        has_api_id: !state.cfg.wyze.api_id.is_empty() && state.cfg.wyze.api_id != "your_api_id",
    })
}

#[derive(Deserialize)]
struct LoginRequest {
    #[serde(default)]
    api_id: String,
    #[serde(default)]
    api_key: String,
    email: String,
    password: String,
}

async fn auth_login(
    State(state): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> Response {
    let mut wyze_cfg = state.cfg.wyze.clone();
    if !req.api_id.trim().is_empty() {
        wyze_cfg.api_id = req.api_id.trim().to_string();
    }
    if !req.api_key.trim().is_empty() {
        wyze_cfg.api_key = req.api_key.trim().to_string();
    }

    let auth = match WyzeAuthClient::new(wyze_cfg.clone()) {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    match auth.begin_login(req.email.trim(), &req.password).await {
        Ok(LoginStepResult::Authenticated(tokens)) => {
            if let Err(e) = auth.save_tokens_to_cache(&tokens) {
                warn!("Could not save Wyze tokens: {e}");
            }
            match fetch_cameras(&auth, &tokens, &state.cfg).await {
                Ok(cams) => {
                    let count = cams.len();
                    info!("Web login succeeded; discovered {count} camera(s)");
                    state.hub.reload(cams, Some(tokens)).await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "status": "ok", "cameras": count })),
                    )
                        .into_response()
                }
                Err(e) => (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({
                        "error": format!("Logged in, but failed to fetch cameras: {e}")
                    })),
                )
                    .into_response(),
            }
        }
        Ok(LoginStepResult::MfaRequired {
            verification_id,
            password_hash,
        }) => {
            let challenge_id = Uuid::new_v4().to_string();
            let mut map = state.pending_mfa.lock().await;
            // Prune expired challenges (> 5 min)
            map.retain(|_, v| v.created_at.elapsed() < Duration::from_secs(300));
            map.insert(
                challenge_id.clone(),
                PendingMfa {
                    api_id: wyze_cfg.api_id,
                    api_key: wyze_cfg.api_key,
                    email: req.email.trim().to_string(),
                    password_hash,
                    verification_id,
                    created_at: Instant::now(),
                },
            );
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "mfa_required",
                    "challenge_id": challenge_id
                })),
            )
                .into_response()
        }
        Err(e) => {
            warn!("Web Wyze login failed for {}: {e}", req.email.trim());
            (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct MfaRequest {
    challenge_id: String,
    code: String,
}

async fn auth_mfa(State(state): State<AppState>, Json(req): Json<MfaRequest>) -> Response {
    let pending = {
        let mut map = state.pending_mfa.lock().await;
        map.remove(&req.challenge_id)
    };

    let Some(p) = pending else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "2FA session expired. Please sign in again." })),
        )
            .into_response();
    };

    if p.created_at.elapsed() >= Duration::from_secs(300) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "2FA session expired. Please sign in again." })),
        )
            .into_response();
    }

    let mut wyze_cfg = state.cfg.wyze.clone();
    wyze_cfg.api_id = p.api_id;
    wyze_cfg.api_key = p.api_key;

    let auth = match WyzeAuthClient::new(wyze_cfg) {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    match auth
        .complete_totp_login(&p.email, &p.password_hash, &p.verification_id, &req.code)
        .await
    {
        Ok(tokens) => {
            if let Err(e) = auth.save_tokens_to_cache(&tokens) {
                warn!("Could not save Wyze tokens: {e}");
            }
            match fetch_cameras(&auth, &tokens, &state.cfg).await {
                Ok(cams) => {
                    let count = cams.len();
                    info!("Web 2FA login succeeded; discovered {count} camera(s)");
                    state.hub.reload(cams, Some(tokens)).await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "status": "ok", "cameras": count })),
                    )
                        .into_response()
                }
                Err(e) => (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({
                        "error": format!("2FA succeeded, but failed to fetch cameras: {e}")
                    })),
                )
                    .into_response(),
            }
        }
        Err(e) => {
            warn!("Web Wyze 2FA login failed for {}: {e}", p.email);
            (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response()
        }
    }
}

async fn auth_logout(State(state): State<AppState>) -> Response {
    if let Ok(auth) = WyzeAuthClient::new(state.cfg.wyze.clone()) {
        let _ = auth.clear_token_cache();
    }
    state.hub.reload(Vec::new(), None).await;
    info!("Cleared Wyze tokens and active camera sessions");
    (StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))).into_response()
}

async fn list_cameras(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.hub.list_statuses().await)
}

async fn whep_handler(
    State(state): State<AppState>,
    Path(camera_id): Path<String>,
    offer_sdp: String,
) -> Response {
    let Some(slot) = state.hub.get(&camera_id).await else {
        return (StatusCode::NOT_FOUND, "Camera not found").into_response();
    };

    match handle_whep_offer(slot, offer_sdp, state.cfg.streaming.enable_audio).await {
        Ok(answer_sdp) => (
            StatusCode::CREATED,
            [(header::CONTENT_TYPE, "application/sdp")],
            answer_sdp,
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("WHEP negotiation failed: {e}"),
        )
            .into_response(),
    }
}

async fn ws_handler(
    State(state): State<AppState>,
    Path(camera_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(slot) = state.hub.get(&camera_id).await else {
        return (StatusCode::NOT_FOUND, "Camera not found").into_response();
    };
    ws.on_upgrade(move |socket| handle_ws_stream(socket, slot))
}
