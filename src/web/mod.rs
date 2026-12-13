pub mod assets;

use crate::config::AppConfig;
use crate::stream::hub::StreamHub;
use crate::stream::mse_out::handle_ws_stream;
use crate::stream::webrtc_out::handle_whep_offer;
use axum::extract::{Path, Request, State, WebSocketUpgrade};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use std::sync::Arc;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;

#[derive(Clone)]
pub struct AppState {
    pub hub: Arc<StreamHub>,
    pub cfg: Arc<AppConfig>,
}

pub fn build_router(state: AppState) -> Router {
    let api = Router::new()
        .route("/api/health", get(health))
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

    // Allow health checks without auth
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

async fn list_cameras(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.hub.list_statuses().await)
}

async fn whep_handler(
    State(state): State<AppState>,
    Path(camera_id): Path<String>,
    offer_sdp: String,
) -> Response {
    let Some(slot) = state.hub.get(&camera_id) else {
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
    let Some(slot) = state.hub.get(&camera_id) else {
        return (StatusCode::NOT_FOUND, "Camera not found").into_response();
    };
    ws.on_upgrade(move |socket| handle_ws_stream(socket, slot))
}
