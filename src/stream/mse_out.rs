use crate::ingest::MediaPacket;
use crate::stream::hub::CameraSlot;
use axum::extract::ws::{Message, WebSocket};
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{debug, info};

/// WebSocket binary Annex-B H.264 stream endpoint (`GET /api/ws/:camera_id`)
/// useful as a TCP fallback or for custom players/diagnostics when UDP WebRTC is blocked.
pub async fn handle_ws_stream(mut socket: WebSocket, slot: Arc<CameraSlot>) {
    let cam_name = slot.info.nickname.clone();
    info!(camera = %cam_name, "WebSocket stream viewer connected");
    let mut sub = slot.subscribe().await;
    let mut saw_keyframe = false;

    loop {
        tokio::select! {
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(p))) => {
                        let _ = socket.send(Message::Pong(p)).await;
                    }
                    _ => {}
                }
            }
            pkt = sub.rx.recv() => {
                match pkt {
                    Ok(MediaPacket::Video(vf)) => {
                        if !saw_keyframe && !vf.is_keyframe {
                            continue;
                        }
                        saw_keyframe = true;
                        if socket.send(Message::Binary(vf.data.to_vec())).await.is_err() {
                            break;
                        }
                    }
                    Ok(MediaPacket::Audio(_)) => {}
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        debug!(camera = %cam_name, skipped = n, "WS viewer lagged");
                        saw_keyframe = false;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }

    info!(camera = %cam_name, "WebSocket stream viewer disconnected");
}
