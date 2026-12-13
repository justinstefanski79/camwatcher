use crate::config::{StreamMode, StreamingConfig};
use crate::ingest::{build_ingest, MediaPacket};
use crate::wyze::auth::WyzeTokens;
use crate::wyze::devices::CameraInfo;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, watch, Mutex, RwLock};
use tracing::{info, warn};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamState {
    Idle,
    Connecting,
    Streaming,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct CameraRuntimeStatus {
    pub id: String,
    pub nickname: String,
    pub model: String,
    pub product_model: String,
    pub firmware_ver: String,
    pub ip: Option<String>,
    pub protocol: String,
    pub is_online: bool,
    pub state: StreamState,
    pub viewers: usize,
    pub frames_received: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub last_error: Option<String>,
}

struct ActiveRunner {
    shutdown_tx: watch::Sender<bool>,
}

pub struct CameraSlot {
    pub info: CameraInfo,
    tx: broadcast::Sender<MediaPacket>,
    tokens: Option<WyzeTokens>,
    streaming_cfg: StreamingConfig,
    viewers: AtomicUsize,
    frames_received: AtomicU64,
    state: RwLock<StreamState>,
    dims: RwLock<(Option<u32>, Option<u32>)>,
    last_error: RwLock<Option<String>>,
    runner: Mutex<Option<ActiveRunner>>,
}

impl CameraSlot {
    pub fn new(
        info: CameraInfo,
        tokens: Option<WyzeTokens>,
        streaming_cfg: StreamingConfig,
    ) -> Arc<Self> {
        let (tx, _) = broadcast::channel(128);
        Arc::new(Self {
            info,
            tx,
            tokens,
            streaming_cfg,
            viewers: AtomicUsize::new(0),
            frames_received: AtomicU64::new(0),
            state: RwLock::new(StreamState::Idle),
            dims: RwLock::new((None, None)),
            last_error: RwLock::new(None),
            runner: Mutex::new(None),
        })
    }

    pub async fn status(&self) -> CameraRuntimeStatus {
        let (w, h) = *self.dims.read().await;
        CameraRuntimeStatus {
            id: self.info.id.clone(),
            nickname: self.info.nickname.clone(),
            model: self.info.model.display_name(),
            product_model: self.info.product_model.clone(),
            firmware_ver: self.info.firmware_ver.clone(),
            ip: self.info.ip.clone(),
            protocol: self.info.protocol.label().to_string(),
            is_online: self.info.is_online,
            state: self.state.read().await.clone(),
            viewers: self.viewers.load(Ordering::Relaxed),
            frames_received: self.frames_received.load(Ordering::Relaxed),
            width: w,
            height: h,
            last_error: self.last_error.read().await.clone(),
        }
    }

    pub async fn ensure_started(self: &Arc<Self>) {
        let mut guard = self.runner.lock().await;
        if guard.is_some() {
            return;
        }

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        *guard = Some(ActiveRunner { shutdown_tx });
        drop(guard);

        let slot = Arc::clone(self);
        tokio::spawn(async move {
            slot.run_ingest_loop(shutdown_rx).await;
        });
    }

    async fn run_ingest_loop(self: Arc<Self>, mut shutdown_rx: watch::Receiver<bool>) {
        let ingest = build_ingest(&self.info, self.tokens.clone());
        let mut backoff_secs = 2u64;

        // Spawn a lightweight tap to update frame counters & dimensions
        let mut tap_rx = self.tx.subscribe();
        let tap_slot = Arc::clone(&self);
        let mut tap_shutdown = shutdown_rx.clone();
        let tap_handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tap_shutdown.changed() => {
                        if *tap_shutdown.borrow() { break; }
                    }
                    pkt = tap_rx.recv() => {
                        match pkt {
                            Ok(MediaPacket::Video(vf)) => {
                                tap_slot.frames_received.fetch_add(1, Ordering::Relaxed);
                                if vf.width.is_some() && vf.height.is_some() {
                                    *tap_slot.dims.write().await = (vf.width, vf.height);
                                }
                                *tap_slot.state.write().await = StreamState::Streaming;
                                *tap_slot.last_error.write().await = None;
                            }
                            Ok(MediaPacket::Audio(_)) => {}
                            Err(broadcast::error::RecvError::Lagged(_)) => {}
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        });

        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            *self.state.write().await = StreamState::Connecting;
            match ingest.run(self.tx.clone(), shutdown_rx.clone()).await {
                Ok(()) => {
                    info!(camera = %self.info.nickname, "Camera ingest stopped cleanly");
                    break;
                }
                Err(e) => {
                    warn!(camera = %self.info.nickname, "Camera ingest error: {e}");
                    *self.state.write().await = StreamState::Error;
                    *self.last_error.write().await = Some(e.to_string());
                }
            }

            // Reconnect with exponential backoff if still needed
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {
                    backoff_secs = (backoff_secs * 2).min(30);
                }
            }
        }

        tap_handle.abort();
        *self.state.write().await = StreamState::Idle;
        let mut guard = self.runner.lock().await;
        *guard = None;
    }

    pub async fn subscribe(self: &Arc<Self>) -> StreamSubscription {
        self.viewers.fetch_add(1, Ordering::SeqCst);
        self.ensure_started().await;
        StreamSubscription {
            slot: Arc::clone(self),
            rx: self.tx.subscribe(),
        }
    }

    fn on_viewer_dropped(self: Arc<Self>) {
        let remaining = self.viewers.fetch_sub(1, Ordering::SeqCst).saturating_sub(1);
        if remaining == 0 && self.streaming_cfg.mode == StreamMode::OnDemand {
            let idle = Duration::from_secs(self.streaming_cfg.idle_timeout_secs);
            tokio::spawn(async move {
                tokio::time::sleep(idle).await;
                if self.viewers.load(Ordering::SeqCst) == 0 {
                    let mut guard = self.runner.lock().await;
                    if let Some(runner) = guard.take() {
                        info!(
                            camera = %self.info.nickname,
                            "No active viewers for {}s; pausing on-demand stream",
                            idle.as_secs()
                        );
                        let _ = runner.shutdown_tx.send(true);
                    }
                }
            });
        }
    }
}

pub struct StreamSubscription {
    slot: Arc<CameraSlot>,
    pub rx: broadcast::Receiver<MediaPacket>,
}

impl Drop for StreamSubscription {
    fn drop(&mut self) {
        Arc::clone(&self.slot).on_viewer_dropped();
    }
}

pub struct StreamHub {
    slots: HashMap<String, Arc<CameraSlot>>,
    order: Vec<String>,
}

impl StreamHub {
    pub fn new(
        cameras: Vec<CameraInfo>,
        tokens: Option<WyzeTokens>,
        streaming_cfg: StreamingConfig,
    ) -> Arc<Self> {
        let mut slots = HashMap::new();
        let mut order = Vec::with_capacity(cameras.len());
        for cam in cameras {
            let id = cam.id.clone();
            let slot = CameraSlot::new(cam, tokens.clone(), streaming_cfg.clone());
            order.push(id.clone());
            slots.insert(id, slot);
        }
        let hub = Arc::new(Self { slots, order });

        if streaming_cfg.mode == StreamMode::AlwaysOn {
            let hub_clone = Arc::clone(&hub);
            tokio::spawn(async move {
                for id in &hub_clone.order {
                    if let Some(slot) = hub_clone.slots.get(id) {
                        slot.ensure_started().await;
                    }
                }
            });
        }

        hub
    }

    pub fn get(&self, camera_id: &str) -> Option<Arc<CameraSlot>> {
        self.slots.get(camera_id).cloned()
    }

    pub async fn list_statuses(&self) -> Vec<CameraRuntimeStatus> {
        let mut out = Vec::with_capacity(self.order.len());
        for id in &self.order {
            if let Some(slot) = self.slots.get(id) {
                out.push(slot.status().await);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wyze::devices::demo_cameras;

    #[tokio::test]
    async fn on_demand_stream_starts_delivers_frames_and_stops() {
        let cfg = StreamingConfig {
            mode: StreamMode::OnDemand,
            idle_timeout_secs: 1,
            ..Default::default()
        };
        let hub = StreamHub::new(demo_cameras(), None, cfg);
        let slot = hub.get("front-porch-v4").unwrap();

        let mut sub = slot.subscribe().await;
        let pkt = tokio::time::timeout(Duration::from_secs(2), sub.rx.recv())
            .await
            .expect("timed out waiting for demo frame")
            .expect("broadcast recv error");

        match pkt {
            MediaPacket::Video(vf) => assert!(vf.is_keyframe),
            _ => panic!("expected demo video frame"),
        }

        drop(sub);
        tokio::time::sleep(Duration::from_millis(1300)).await;
        let status = slot.status().await;
        assert_eq!(status.viewers, 0);
        assert!(matches!(status.state, StreamState::Idle));
    }
}
