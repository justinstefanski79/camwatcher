use crate::ingest::{CameraIngest, MediaPacket, VideoFrame};
use crate::media::h264::H264StreamState;
use crate::wyze::auth::WyzeTokens;
use crate::wyze::devices::{CameraInfo, IngestProtocol};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tracing::{info, warn};
use webrtc::api::media_engine::MediaEngine;
use webrtc::api::APIBuilder;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::rtp_transceiver::rtp_codec::RTPCodecType;

const WYZE_KVS_SIGNALING_URL: &str = "https://wyze-mars-webcsrv.wyzecam.com/api/v1/kvs/signaling";

#[derive(Debug, Deserialize)]
struct KvsSignalingResponse {
    wss_url: Option<String>,
    ice_servers: Option<Vec<KvsIceServer>>,
    sdp_answer: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct KvsIceServer {
    urls: Vec<String>,
    username: Option<String>,
    credential: Option<String>,
}

/// Pure-Rust AWS Kinesis Video Streams (KVS) WebRTC ingest backend.
/// Used as a fallback for Wyze Cam v4 (`HL_CAM4`) when local TUTK is restricted by firmware
/// and native RTSP is not enabled.
pub struct KvsIngest {
    cam: CameraInfo,
    tokens: Option<WyzeTokens>,
}

impl KvsIngest {
    pub fn new(cam: CameraInfo, tokens: Option<WyzeTokens>) -> Self {
        Self { cam, tokens }
    }
}

#[async_trait]
impl CameraIngest for KvsIngest {
    fn protocol(&self) -> IngestProtocol {
        IngestProtocol::Kvs
    }

    async fn run(
        &self,
        tx: broadcast::Sender<MediaPacket>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<()> {
        let tokens = self.tokens.as_ref().ok_or_else(|| {
            anyhow!(
                "KVS WebRTC fallback for '{}' requires Wyze cloud tokens",
                self.cam.nickname
            )
        })?;

        info!(
            camera = %self.cam.nickname,
            mac = %self.cam.mac,
            "Requesting Wyze KVS WebRTC signaling session"
        );

        let mut media_engine = MediaEngine::default();
        media_engine.register_default_codecs()?;
        let api = APIBuilder::new().with_media_engine(media_engine).build();

        let pc = Arc::new(
            api.new_peer_connection(RTCConfiguration {
                ice_servers: vec![RTCIceServer {
                    urls: vec!["stun:stun.l.google.com:19302".to_string()],
                    ..Default::default()
                }],
                ..Default::default()
            })
            .await?,
        );

        pc.add_transceiver_from_kind(RTPCodecType::Video, None)
            .await?;
        pc.add_transceiver_from_kind(RTPCodecType::Audio, None)
            .await?;

        let offer = pc.create_offer(None).await?;
        pc.set_local_description(offer.clone()).await?;

        let http = Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?;
        let resp: KvsSignalingResponse = http
            .post(WYZE_KVS_SIGNALING_URL)
            .bearer_auth(&tokens.access_token)
            .json(&json!({
                "mac": self.cam.mac,
                "product_model": self.cam.product_model,
                "sdp_offer": offer.sdp,
                "ts": Utc::now().timestamp_millis(),
            }))
            .send()
            .await
            .context("Failed to reach Wyze KVS signaling endpoint")?
            .json()
            .await
            .context("Failed to parse Wyze KVS signaling response")?;

        if let Some(answer_sdp) = resp.sdp_answer {
            let answer = RTCSessionDescription::answer(answer_sdp)?;
            pc.set_remote_description(answer).await?;
        } else if let Some(wss) = resp.wss_url {
            warn!(
                camera = %self.cam.nickname,
                wss_url = %wss,
                ice_count = resp.ice_servers.as_ref().map(|v| v.len()).unwrap_or(0),
                "Received KVS WSS channel URL without direct SDP answer; waiting for peer track"
            );
        } else {
            return Err(anyhow!(
                "Wyze KVS signaling returned neither sdp_answer nor wss_url for '{}'",
                self.cam.nickname
            ));
        }

        let tx_clone = tx.clone();
        let cam_name = self.cam.nickname.clone();
        pc.on_track(Box::new(move |track, _, _| {
            let tx_inner = tx_clone.clone();
            let name = cam_name.clone();
            Box::pin(async move {
                info!(camera = %name, kind = %track.kind(), "KVS remote WebRTC track attached");
                let mut h264 = H264StreamState::default();
                let mut buf = vec![0u8; 65536];
                while let Ok((rtp, _)) = track.read(&mut buf).await {
                    if track.kind() == RTPCodecType::Video {
                        let (normalized, is_keyframe) = h264.process_annex_b(&rtp.payload);
                        let _ = tx_inner.send(MediaPacket::Video(VideoFrame {
                            data: normalized,
                            is_keyframe,
                            duration: Duration::from_millis(40),
                            width: Some(2560),
                            height: Some(1440),
                        }));
                    }
                }
            })
        }));

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!(camera = %self.cam.nickname, "Closing KVS WebRTC session");
                        let _ = pc.close().await;
                        break;
                    }
                }
            }
        }

        Ok(())
    }
}
